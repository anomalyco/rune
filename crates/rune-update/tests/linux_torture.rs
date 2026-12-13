//! Linux real-subprocess torture suite for `rune-update` (`13` CI tests + `1` `#[ignore]`
//! privileged `vps` hardware/mount-namespace test).

#![cfg(all(target_os = "linux", feature = "test-hooks"))]
#![allow(unsafe_code)]

mod support;

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::io::{BufReader, Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune_core::time::now;
use rune_update::apply::{LinuxApplyArgs, build_linux_apply_argv};
use rune_update::config::UpdaterConfig;
use rune_update::fault::{FaultAction, FaultPlan, FaultSite, Timeouts, with_fault_plan};
use rune_update::linux::clone::{CopyMethod, FAULT_LINUX_CLONE, LinuxCloner};
use rune_update::linux::dirfd::{self, VerifiedDir};
use rune_update::linux::env::{safe_cwd, scrub_appimage_env_vars};
use rune_update::linux::receipt::{
    StagedKind, StagedLinux, StagedMeta, read_installed_receipt, read_staged_receipt,
    stat_staged_payload, stat_staged_unpacked_bin, sync_installed_receipt, take_apply_failure,
    write_staged_receipt,
};
use rune_update::linux::spawn::{spawn_supervisor_with_exe, sweep_stale_siblings};
use rune_update::linux::unpacked::{
    INSTALL_SCHEMA, InstallReceipt, UNPACKED_SUBDIR, install_linux, read_install_receipt,
    uninstall_linux, write_install_receipt,
};
use rune_update::linux::xdg::{
    desktop_entry_content, desktop_owned_by_prefix, quote_desktop_exec,
    refresh_xdg_registration_with_timeout,
};
use rune_update::linux::{LinuxUpdateConfig, appimage, delta};
use rune_update::model::BuildChannel;
use rune_update::store::{MemoryUpdateStore, UpdateStore as _};
use rune_update::tx::linux::{
    FAULT_SWAP_EXCHANGE, FAULT_SWAP_HARDLINK_BACKUP, FAULT_SWAP_THREE_STEP_PLACE_NEW,
    verify_ready_receipt,
};
use rune_update::tx::{BundleTx, TxState};

use support::probe_builder::{ProbeSpec, stamp_probe_binary};
use support::proc_inspect::{kill_and_reap, wait_child_timeout};

fn probe_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_rune-update-probe"))
}

fn spec<'a>(app: &'a str, version: &'a str, mode: &'a str) -> ProbeSpec<'a> {
    ProbeSpec {
        app,
        version,
        channel: "dev",
        mode,
        extra_u64: 0,
    }
}

fn fast_plan() -> FaultPlan {
    FaultPlan {
        timeouts: Timeouts {
            exit_wait_ms: 800,
            main_timeout_ms: 350,
            first_frame_ms: 350,
            fallback_survival_ms: 150,
        },
        ..FaultPlan::default()
    }
}

fn fail_rule(plan: FaultPlan, key: &str, msg: &str) -> FaultPlan {
    plan.with_rule(FaultSite::Custom(key.into()), FaultAction::Fail(msg.into()))
}

fn test_cfg(app: &str, ver: &str) -> LinuxUpdateConfig {
    let mut u = UpdaterConfig::new(app, ver).with_channels(BuildChannel::Dev, "dev");
    u.gui_exe_names = vec![app.to_owned(), "rune-probe".to_owned()];
    u.excluded_sibling_binaries = vec!["opencode-cli".to_owned(), "opencode-pty".to_owned()];
    LinuxUpdateConfig::from_updater(&u)
        .with_package_name(app)
        .with_version_banner_prefix(app)
}

fn mk_dir_0700(p: &Path) {
    fs::create_dir_all(p).unwrap();
    fs::set_permissions(p, Permissions::from_mode(0o700)).unwrap();
}

fn mk_unpacked(root: &Path, pkg: &str, sp: &ProbeSpec<'_>) {
    stamp_probe_binary(&probe_bin(), &root.join("bin").join(pkg), sp).unwrap();
    let rec = InstallReceipt {
        schema: INSTALL_SCHEMA,
        channel: "dev".into(),
        installed_at: 1_700_000_000,
        xdg_registered: false,
        installed_icons: Vec::new(),
    };
    write_install_receipt(root, &rec).unwrap();
}

fn write_ready(
    updates: &Path,
    sha: &str,
    kind: StagedKind,
    payload: &str,
    meta: StagedMeta,
    rdir: &Path,
) {
    let dir = rdir.file_name().unwrap().to_str().unwrap().to_owned();
    let rec = StagedLinux {
        kind,
        version: "2.0.0".into(),
        sha256: sha.into(),
        dir,
        payload: payload.into(),
        root: None,
        dev: meta.dev,
        ino: meta.ino,
        size: meta.size,
        ctime_nsec: meta.ctime_nsec,
        needs_extract_and_run: false,
    };
    write_staged_receipt(updates, &rec).unwrap();
}

fn spawn_exe_sleeper(exe: &Path, ms: u64) -> Child {
    Command::new(exe)
        .args(["--grandchild-sleep", &ms.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn wait_timing(updates: &Path, timeout: Duration) -> serde_json::Value {
    let path = updates.join("apply-timing.json");
    let start = now();
    while now().saturating_duration_since(start) < timeout {
        if let Ok(txt) = fs::read_to_string(&path)
            && let Ok(val) = serde_json::from_str(&txt)
        {
            return val;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {}", path.display());
}

fn ver_of(bin: &Path) -> String {
    let out = Command::new(bin).arg("--version").output().unwrap();
    assert!(
        out.status.success(),
        "--version failed for {}",
        bin.display()
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct HandoffRun {
    res: Result<(), String>,
    dest: PathBuf,
    updates: PathBuf,
    ready_dir: PathBuf,
    old_parent: Child,
}

fn run_handoff(
    sb: &Path,
    unpacked: bool,
    v2_mode: &str,
    plan: FaultPlan,
    relaunch: bool,
    old_ms: u64,
) -> HandoffRun {
    let updates = sb.join("updates");
    mk_dir_0700(&updates);
    let sha = if unpacked { "a" } else { "b" }.repeat(64);
    let ready_dir = updates.join(format!("ready-{sha}-{}-1", std::process::id()));
    mk_dir_0700(&ready_dir);
    let (v1, v2) = (
        spec("rune-app", "1.0.0", "happy"),
        spec("rune-app", "2.0.0", v2_mode),
    );
    let (dest, staged, meta, bin_opt) = if unpacked {
        let dest = sb.join("install");
        mk_unpacked(&dest, "rune-app", &v1);
        let staged = ready_dir.join(UNPACKED_SUBDIR);
        mk_unpacked(&staged, "rune-app", &v2);
        let meta = stat_staged_unpacked_bin(&ready_dir, UNPACKED_SUBDIR, "rune-app").unwrap();
        write_ready(
            &updates,
            &sha,
            StagedKind::Unpacked,
            UNPACKED_SUBDIR,
            meta,
            &ready_dir,
        );
        (dest, staged, meta, Some("rune-app"))
    } else {
        let dest = sb.join("Demo.AppImage");
        stamp_probe_binary(&probe_bin(), &dest, &v1).unwrap();
        let staged = ready_dir.join("update.AppImage");
        stamp_probe_binary(&probe_bin(), &staged, &v2).unwrap();
        let meta = stat_staged_payload(&ready_dir, "update.AppImage").unwrap();
        write_ready(
            &updates,
            &sha,
            StagedKind::AppImage,
            "update.AppImage",
            meta,
            &ready_dir,
        );
        (dest, staged, meta, None)
    };
    let parent_id = dirfd::check_parent_dir(sb, dirfd::effective_uid()).unwrap();
    let cfg = test_cfg("rune-app", "1.0.0");
    let mut old_parent = spawn_exe_sleeper(&probe_bin(), old_ms);
    let res = with_fault_plan(plan, || {
        spawn_supervisor_with_exe(
            &probe_bin(),
            old_parent.id(),
            &dest,
            &staged,
            &ready_dir,
            parent_id,
            meta,
            "2.0.0",
            &sha,
            &updates,
            relaunch,
            false,
            bin_opt,
            &[],
            &cfg,
        )
    });
    if relaunch && res.is_ok() {
        kill_and_reap(&mut old_parent);
    }
    HandoffRun {
        res,
        dest,
        updates,
        ready_dir,
        old_parent,
    }
}

fn run_unpacked(sb: &Path, mode: &str, plan: FaultPlan, rel: bool, ms: u64) -> HandoffRun {
    run_handoff(sb, true, mode, plan, rel, ms)
}

#[test]
fn linux_overlapped_mgr_unpacked_swap_zero_leaks() {
    let sb = support::unique_sandbox("mgr-unpacked");
    let mut r = run_unpacked(&sb, "happy", fast_plan(), true, 5000);
    kill_and_reap(&mut r.old_parent);
    assert!(r.res.is_ok(), "handoff failed: {:?}", r.res);

    let timing = wait_timing(&r.updates, Duration::from_secs(4));
    assert_eq!(timing["ok"], true, "{timing}");
    assert_eq!(timing["swapped_via"], "dir_rename_exchange");
    assert_eq!(timing["launched_via"], "direct_overlapped");
    assert_eq!(ver_of(&r.dest.join("bin/rune-app")), "rune-app 2.0.0 (dev)");
    assert!(!r.ready_dir.exists() && read_staged_receipt(&r.updates).is_none());
    assert_eq!(read_installed_receipt(&r.updates).unwrap().version, "2.0.0");
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_overlapped_mgr_appimage_swap_and_three_fallbacks() {
    let sb = support::unique_sandbox("mgr-appimage");
    let cases: [(&str, &[&str], &str); 3] = [
        ("exchange", &[], "rename_exchange"),
        ("linkat", &[FAULT_SWAP_EXCHANGE], "linkat_renameat"),
        (
            "copybak",
            &[FAULT_SWAP_EXCHANGE, FAULT_SWAP_HARDLINK_BACKUP],
            "copy_backup_renameat",
        ),
    ];
    for (label, faults, want) in cases {
        let dir = sb.join(label);
        fs::create_dir_all(&dir).unwrap();
        let (live, staged) = (dir.join("App.AppImage"), dir.join("staged.AppImage"));
        fs::write(&live, b"v1-payload").unwrap();
        fs::write(&staged, b"v2-payload").unwrap();
        let plan = faults
            .iter()
            .fold(FaultPlan::default(), |p, f| fail_rule(p, f, "sim"));
        with_fault_plan(plan, || {
            let mut tx = BundleTx::new(&live);
            tx.acquire_lock(false).unwrap();
            assert_eq!(tx.swap(&staged).unwrap().strategy, want);
            assert_eq!(fs::read(&live).unwrap(), b"v2-payload");
            tx.rollback().unwrap();
            assert_eq!(tx.state(), TxState::RolledBack);
            assert_eq!(fs::read(&live).unwrap(), b"v1-payload");
        });
    }

    let mut r = run_handoff(&sb, false, "fuse_mount_fail", fast_plan(), true, 5000);
    kill_and_reap(&mut r.old_parent);
    assert!(
        r.res.is_ok(),
        "1-shot FUSE->extract retry failed: {:?}",
        r.res
    );
    let timing = wait_timing(&r.updates, Duration::from_secs(4));
    assert_eq!(timing["ok"], true);
    assert!(timing["marks_delta_us"]["helper.spawned_extract_retry"].is_u64());
    assert_eq!(ver_of(&r.dest), "rune-app 2.0.0 (dev)");
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_unpacked_three_step_fallback_and_place_new_restore() {
    let sb = support::unique_sandbox("three-step");
    let sub_ok = sb.join("ok");
    fs::create_dir_all(&sub_ok).unwrap();
    let p_ok = fail_rule(fast_plan(), FAULT_SWAP_EXCHANGE, "enosys");
    let mut r = run_unpacked(&sub_ok, "happy", p_ok, true, 5000);
    kill_and_reap(&mut r.old_parent);
    assert!(r.res.is_ok(), "3-step fallback failed: {:?}", r.res);
    let timing = wait_timing(&r.updates, Duration::from_secs(4));
    assert_eq!(timing["ok"], true);
    assert_eq!(timing["swapped_via"], "dir_three_step_renameat");
    assert_eq!(ver_of(&r.dest.join("bin/rune-app")), "rune-app 2.0.0 (dev)");

    let sub_fail = sb.join("fail");
    fs::create_dir_all(&sub_fail).unwrap();
    let p_fail = fail_rule(
        fail_rule(fast_plan(), FAULT_SWAP_EXCHANGE, "enosys"),
        FAULT_SWAP_THREE_STEP_PLACE_NEW,
        "eio",
    );
    let mut r2 = run_unpacked(&sub_fail, "happy", p_fail, true, 200);
    kill_and_reap(&mut r2.old_parent);
    assert!(r2.res.is_err());
    assert_eq!(
        ver_of(&r2.dest.join("bin/rune-app")),
        "rune-app 1.0.0 (dev)"
    );
    wait_timing(&r2.updates, Duration::from_secs(3));
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_pre_m_crash_corrupt_wrong_arch_and_hang_zero_blackout() {
    let sb = support::unique_sandbox("pre-m-faults");
    for (name, mode) in [("crash", "crash_before_m"), ("hang", "hang_before_m")] {
        let dir = sb.join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut r = run_unpacked(&dir, mode, fast_plan(), true, 100);
        kill_and_reap(&mut r.old_parent);
        assert!(r.res.is_err(), "{name} must fail before M");
        let timing = wait_timing(&r.updates, Duration::from_secs(3));
        assert_eq!(timing["ok"], false);
        assert!(timing["marks_delta_us"]["helper.rolled_back"].is_u64());
        assert_eq!(ver_of(&r.dest.join("bin/rune-app")), "rune-app 1.0.0 (dev)");
        assert!(!r.ready_dir.exists() && take_apply_failure(&r.updates).is_some());
    }

    let bad = sb.join("corrupt.bin");
    fs::write(&bad, b"not-an-elf").unwrap();
    assert!(appimage::validate_elf64_host_header(&bad, "corrupt").is_err());
    let mut wrong = [0u8; 72];
    wrong[0..6].copy_from_slice(b"\x7fELF\x02\x01");
    let bad_mach: u16 = if cfg!(target_arch = "x86_64") {
        183
    } else {
        62
    };
    wrong[18..20].copy_from_slice(&bad_mach.to_le_bytes());
    let wa = sb.join("wrong-arch.AppImage");
    fs::write(&wa, wrong).unwrap();
    assert!(appimage::validate_appimage_header(&wa).is_err());
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_parent_ctrl_pipe_early_drop_completes_rollback_cleanly() {
    let sb = support::unique_sandbox("ctrl-drop");
    let updates = sb.join("updates");
    mk_dir_0700(&updates);
    let dest = sb.join("install");
    mk_unpacked(&dest, "rune-app", &spec("rune-app", "1.0.0", "happy"));
    let sha = "c".repeat(64);
    let ready_dir = updates.join(format!("ready-{sha}-{}-1", std::process::id()));
    mk_dir_0700(&ready_dir);
    mk_unpacked(
        &ready_dir.join(UNPACKED_SUBDIR),
        "rune-app",
        &spec("rune-app", "2.0.0", "hang_before_m"),
    );
    let meta = stat_staged_unpacked_bin(&ready_dir, UNPACKED_SUBDIR, "rune-app").unwrap();
    let parent_id = dirfd::check_parent_dir(&sb, dirfd::effective_uid()).unwrap();

    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: valid 2-element array for pipe2.
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    let (ctrl_r, ctrl_w) = (fds[0], fds[1]);
    let mut args = LinuxApplyArgs {
        wait: std::process::id(),
        dest: dest.clone(),
        ready_dir,
        staged_name: UNPACKED_SUBDIR.into(),
        parent_dev: parent_id.0,
        parent_ino: parent_id.1,
        staged_dev: meta.dev,
        staged_ino: meta.ino,
        staged_size: meta.size,
        staged_ctime: meta.ctime_nsec,
        version: "2.0.0".into(),
        sha256: sha,
        updates: updates.clone(),
        cwd: sb.clone(),
        ctrl_fd: 3,
        relaunch: true,
        unpacked: true,
        bin_name: "rune-app".into(),
        ..LinuxApplyArgs::default()
    };
    args.extract_and_run = false;
    let mut cmd = Command::new(probe_bin());
    cmd.args(build_linux_apply_argv(&args))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: async-signal-safe dup2 in pre_exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::dup2(ctrl_w, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut sup = cmd.spawn().unwrap();
    // SAFETY: closing ctrl_w then ctrl_r signals POLLHUP to supervisor.
    unsafe {
        libc::close(ctrl_w);
        std::thread::sleep(Duration::from_millis(60));
        libc::close(ctrl_r);
    }
    assert!(
        !wait_child_timeout(&mut sup, Duration::from_secs(4))
            .unwrap()
            .unwrap()
            .success()
    );
    let timing = wait_timing(&updates, Duration::from_secs(2));
    assert!(timing["marks_delta_us"]["helper.rolled_back"].is_u64());
    assert_eq!(ver_of(&dest.join("bin/rune-app")), "rune-app 1.0.0 (dev)");
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_post_g_pre_r_crash_hang_and_fd_cloexec_grandchild_reap() {
    let sb = support::unique_sandbox("post-g");
    for (name, mode) in [
        ("crash-r", "crash_after_g_before_r"),
        ("hang-r-sigterm", "hang_after_g_before_r:ignore_sigterm"),
    ] {
        let dir = sb.join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut r = run_unpacked(&dir, mode, fast_plan(), true, 5000);
        kill_and_reap(&mut r.old_parent);
        assert!(
            r.res.is_ok(),
            "parent saw 'M' before post-G failure: {:?}",
            r.res
        );
        let timing = wait_timing(&r.updates, Duration::from_secs(4));
        assert_eq!(timing["ok"], false, "{name}: {timing}");
        assert!(timing["marks_delta_us"]["helper.rolled_back"].is_u64());
        assert_eq!(ver_of(&r.dest.join("bin/rune-app")), "rune-app 1.0.0 (dev)");
        assert!(take_apply_failure(&r.updates).is_some());
    }

    let gdir = sb.join("grandchild");
    fs::create_dir_all(&gdir).unwrap();
    let mut rg = run_unpacked(&gdir, "leak_fd_grandchild", fast_plan(), true, 5000);
    kill_and_reap(&mut rg.old_parent);
    assert!(rg.res.is_ok());
    assert_eq!(wait_timing(&rg.updates, Duration::from_secs(4))["ok"], true);
    assert_eq!(
        ver_of(&rg.dest.join("bin/rune-app")),
        "rune-app 2.0.0 (dev)"
    );
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_rollback_rename_failure_retains_stage_and_records_error() {
    let sb = support::unique_sandbox("rollback-fail");
    let plan = fast_plan().with_rule(FaultSite::RollbackFail, FaultAction::Fail("erofs".into()));
    let mut r = run_unpacked(&sb, "crash_before_m", plan, true, 100);
    kill_and_reap(&mut r.old_parent);
    assert!(r.res.is_err());
    assert_eq!(wait_timing(&r.updates, Duration::from_secs(3))["ok"], false);
    assert!(
        r.ready_dir.exists(),
        "stage must be retained on rollback failure"
    );
    assert!(
        take_apply_failure(&r.updates)
            .unwrap()
            .contains("rollback failed")
    );
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_install_on_quit_receipt_promotion_and_external_invalidation() {
    let sb = support::unique_sandbox("install-on-quit");
    let mut r = run_unpacked(&sb, "happy", fast_plan(), false, 60);
    assert!(r.res.is_ok());
    wait_child_timeout(&mut r.old_parent, Duration::from_secs(2)).ok();
    let timing = wait_timing(&r.updates, Duration::from_secs(4));
    assert_eq!(timing["ok"], true);
    assert_eq!(timing["relaunch"], false);
    assert!(!r.ready_dir.exists());

    let bin = r.dest.join("bin/rune-app");
    assert_eq!(ver_of(&bin), "rune-app 2.0.0 (dev)");
    let store = MemoryUpdateStore::default();
    sync_installed_receipt(&r.updates, &bin, "2.0.0", &store);
    assert_eq!(
        store.load().unwrap().installed_release.unwrap().version,
        "2.0.0"
    );

    let tmp = r.dest.join("bin/rune-app.ext");
    fs::copy(&bin, &tmp).unwrap();
    fs::rename(&tmp, &bin).unwrap();
    sync_installed_receipt(&r.updates, &bin, "2.0.0", &store);
    assert!(read_installed_receipt(&r.updates).is_none());
    assert!(store.load().unwrap().installed_release.is_none());
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_ficlone_latch_fallback_and_ready_delta_chaining() {
    let sb = support::unique_sandbox("ficlone-delta");
    let src = sb.join("src.bin");
    let payload: Vec<u8> = (0u8..=255).cycle().take(128 * 1024).collect();
    fs::write(&src, &payload).unwrap();
    fs::set_permissions(&src, Permissions::from_mode(0o777)).unwrap();

    let (c1, dst1) = (LinuxCloner::new(), sb.join("dst1.bin"));
    let p1 = fail_rule(FaultPlan::default(), FAULT_LINUX_CLONE, "ficlone");
    let o1 = with_fault_plan(p1, || c1.copy_path_or_reflink(&src, &dst1, None)).unwrap();
    assert!(c1.ficlone_disabled() && o1.method == CopyMethod::CopyFileRange);
    assert_eq!(fs::metadata(&dst1).unwrap().mode() & 0o7777, 0o755);

    let (c2, dst2) = (LinuxCloner::new(), sb.join("dst2.bin"));
    let p2 = fail_rule(FaultPlan::default(), FAULT_LINUX_CLONE, "both");
    let o2 = with_fault_plan(p2, || c2.copy_path_or_reflink(&src, &dst2, Some(0o4777))).unwrap();
    assert!(c2.ficlone_disabled() && c2.cfr_disabled() && o2.method == CopyMethod::ReadWrite);
    assert_eq!(fs::metadata(&dst2).unwrap().mode() & 0o7777, 0o755);

    let ready = sb.join("ready-base");
    mk_dir_0700(&ready);
    let base_img = ready.join("update.AppImage");
    fs::write(&base_img, &payload).unwrap();
    let before = stat_staged_payload(&ready, "update.AppImage").unwrap();
    let before_nlink = fs::symlink_metadata(&base_img).unwrap().nlink();

    let ephem = sb.join("delta-base");
    fs::create_dir_all(&ephem).unwrap();
    LinuxCloner::new()
        .copy_path_or_reflink(
            &base_img,
            &ephem.join(delta::APPIMAGE_DELTA_ENTRY),
            Some(0o600),
        )
        .unwrap();
    assert_eq!(
        before,
        stat_staged_payload(&ready, "update.AppImage").unwrap()
    );
    assert_eq!(
        fs::symlink_metadata(&base_img).unwrap().nlink(),
        before_nlink
    );
    fs::remove_dir_all(&sb).ok();
}

fn run_toctou_race(sb: &Path, uid: u32, iters: usize) {
    let [target, decoy, park] = ["race-t", "race-d", "race-p"].map(|n| sb.join(n));
    fs::create_dir_all(&target).unwrap();
    fs::create_dir_all(&decoy).unwrap();
    fs::write(target.join("k"), b"real").unwrap();
    fs::write(decoy.join("k"), b"decoy").unwrap();
    let orig_id = dirfd::check_parent_dir(&target, uid).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = Arc::clone(&stop);
    let (t2, d2, p2) = (target.clone(), decoy.clone(), park.clone());
    let racer = std::thread::spawn(move || {
        while !stop2.load(Ordering::Relaxed) {
            if fs::rename(&t2, &p2).is_ok() {
                fs::rename(&d2, &t2).ok();
                std::thread::yield_now();
                fs::rename(&t2, &d2).ok();
                fs::rename(&p2, &t2).ok();
            }
        }
    });
    for _ in 0..iters {
        if let Ok(vdir) = VerifiedDir::open_pinned(&target, orig_id, uid) {
            let mut s = String::new();
            BufReader::new(vdir.open_regular_ro(c"k").unwrap())
                .read_to_string(&mut s)
                .unwrap();
            assert_eq!(s, "real", "TOCTOU race leaked decoy directory!");
        }
    }
    stop.store(true, Ordering::Relaxed);
    racer.join().unwrap();
}

#[test]
fn linux_verified_dir_toctou_race_1000_iters_and_squat_permissions() {
    let sb = support::unique_sandbox("toctou");
    let uid = dirfd::effective_uid();
    let [ww, n700, real_d, link_d] = ["ww", "n700", "real", "link"].map(|n| sb.join(n));
    for (p, m) in [(&ww, 0o777), (&n700, 0o755), (&real_d, 0o700)] {
        fs::create_dir_all(p).unwrap();
        fs::set_permissions(p, Permissions::from_mode(m)).unwrap();
    }
    symlink(&real_d, &link_d).unwrap();
    assert!(dirfd::check_parent_dir(&ww, uid).is_err());
    assert!(VerifiedDir::open_private_0700(&n700, uid).is_err());
    assert!(dirfd::check_parent_dir(&link_d, uid).is_err());
    run_toctou_race(&sb, uid, 1000);
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_install_uninstall_cli_data_guard_xdg_escaping_and_timeout() {
    let sb = support::unique_sandbox("install-cli");
    let cfg =
        test_cfg("rune-cli-test", "1.0.0").with_legacy_desktop_marker("X-OpenCode-Managed=true");
    let esc = quote_desktop_exec(Path::new("/opt/My App/50% $ok \"q\"\\bin")).unwrap();
    assert!(esc.contains("%%") && esc.contains("\\\\"), "escaped={esc}");
    assert!(quote_desktop_exec(Path::new("/bad/\npath")).is_err());

    let data_dir = sb.join("user-data");
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(data_dir.join("opencode.sqlite"), b"db").unwrap();
    assert!(install_linux(&cfg, Some(&data_dir), Some(&probe_bin()), false).is_err());
    assert!(uninstall_linux(&cfg, Some(&data_dir)).is_err());

    let prefix = sb.join("prefix-inst");
    assert_eq!(
        install_linux(&cfg, Some(&prefix), Some(&probe_bin()), false).unwrap(),
        prefix
    );
    assert!(read_install_receipt(&prefix).is_some() && prefix.join("bin/rune-cli-test").is_file());

    let legacy_desktop = sb.join("legacy.desktop");
    let dtxt = format!(
        "[Desktop Entry]\nName=T\nX-OpenCode-Managed=true\nX-OpenCode-Prefix={}\n",
        prefix.display()
    );
    fs::write(&legacy_desktop, dtxt).unwrap();
    assert!(desktop_owned_by_prefix(
        &legacy_desktop,
        &prefix,
        &cfg,
        dirfd::effective_uid()
    ));
    assert!(
        desktop_entry_content(&prefix, &cfg)
            .unwrap()
            .contains("X-Rune-Managed=true")
    );

    let t0 = now();
    refresh_xdg_registration_with_timeout(&prefix, &[], &cfg, Duration::from_millis(200)).ok();
    assert!(now().saturating_duration_since(t0) < Duration::from_secs(2));
    uninstall_linux(&cfg, Some(&prefix)).unwrap();
    assert!(!prefix.exists());
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_sweep_stale_siblings_positive_gui_identity() {
    let sb = support::unique_sandbox("sweep-siblings");
    let cfg = test_cfg("rune-gui", "1.0.0");
    let (old_gui, sidecar) = (sb.join("old/bin/rune-gui"), sb.join("opencode-cli"));
    let happy = spec("rune-gui", "1.0.0", "happy");
    stamp_probe_binary(&probe_bin(), &old_gui, &happy).unwrap();
    stamp_probe_binary(&probe_bin(), &sidecar, &happy).unwrap();

    let mut stale_gui = spawn_exe_sleeper(&old_gui, 5000);
    let mut keep_cli = spawn_exe_sleeper(&sidecar, 5000);
    std::thread::sleep(Duration::from_millis(40));
    assert!(sweep_stale_siblings(0, 0, &sb.join("new"), Some(&old_gui), &cfg) >= 1);
    assert!(
        wait_child_timeout(&mut stale_gui, Duration::from_secs(2))
            .unwrap()
            .is_some()
    );
    assert!(keep_cli.try_wait().unwrap().is_none());
    kill_and_reap(&mut keep_cli);
    kill_and_reap(&mut stale_gui);
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_env_scrub_ld_preload_whitespace_colon_and_old_appdir_cwd() {
    let sb = support::unique_sandbox("env-scrub");
    let old_ad = PathBuf::from("/tmp/.mount_RuneOld123");
    let pairs = [
        ("APPIMAGE", "/opt/Old.AppImage"),
        ("TARGET_APPIMAGE", "/opt/Old.AppImage"),
        ("RUNE_UPDATE_READY_FD", "3"),
        ("OPENCODE_UPDATE_WAIT_FD", "4"),
        ("CUSTOM_LEGACY_READY_FD", "5"),
        ("XDG_ACTIVATION_TOKEN", "tok-123"),
        (
            "LD_LIBRARY_PATH",
            "/tmp/.mount_RuneOld123/usr/lib:/usr/local/lib",
        ),
        (
            "LD_PRELOAD",
            "/tmp/.mount_RuneOld123/a.so /usr/lib/keep.so:/tmp/.mount_RuneOld123/b.so\t/lib/ok.so",
        ),
    ];
    let base: Vec<(OsString, OsString)> = pairs
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    let out = scrub_appimage_env_vars(&base, Some(&old_ad), Some("CUSTOM_LEGACY"));
    let get = |k: &str| {
        out.iter()
            .find(|(ek, _)| ek == k)
            .map(|(_, v)| v.to_string_lossy().into_owned())
    };
    assert!(get("APPIMAGE").is_none() && get("TARGET_APPIMAGE").is_none());
    assert!(get("RUNE_UPDATE_READY_FD").is_none() && get("OPENCODE_UPDATE_WAIT_FD").is_none());
    assert!(get("CUSTOM_LEGACY_READY_FD").is_none());
    assert_eq!(get("APPIMAGELAUNCHER_DISABLE").as_deref(), Some("1"));
    assert_eq!(get("XDG_ACTIVATION_TOKEN").as_deref(), Some("tok-123"));
    assert_eq!(get("LD_LIBRARY_PATH").as_deref(), Some("/usr/local/lib"));
    assert_eq!(
        get("LD_PRELOAD").as_deref(),
        Some("/usr/lib/keep.so:/lib/ok.so")
    );

    let no_exec = sb.join("no-x");
    fs::create_dir_all(&no_exec).unwrap();
    fs::set_permissions(&no_exec, Permissions::from_mode(0o600)).unwrap();
    assert_ne!(safe_cwd(Some(&no_exec), Some(&no_exec), Some(&sb)), no_exec);
    fs::set_permissions(&no_exec, Permissions::from_mode(0o700)).ok();

    let rdir = sb.join("ready-dir");
    let rec = rune_core::handoff::ReadyReceipt::new(std::process::id(), "app.test", 12, "2.0.0");
    rec.write_in(Some(rdir.as_os_str())).unwrap().unwrap();
    let got = verify_ready_receipt(
        &rdir,
        "app.test",
        std::process::id(),
        Duration::from_millis(200),
    )
    .unwrap();
    assert!(got.contains("\"bundle_id\":\"app.test\""));
    fs::remove_dir_all(&sb).ok();
}

fn run_ok(prog: &str, args: &[&str]) {
    assert!(
        Command::new(prog).args(args).status().unwrap().success(),
        "{prog} {args:?}"
    );
}

/// Privileged Linux hardware/filesystem torture test run on `vps` inside `unshare --mount
/// --propagation private`: real 16 MiB loopback ext4 `ENOSPC`, `EROFS` ro-bind, `noexec` tmpfs,
/// Type-2 ELF64+SquashFS AppImage + masked `/dev/fuse`, `cachestat(2)`, and 10,000-iter TOCTOU.
#[test]
#[ignore]
fn vps_privileged_enospc_erofs_fuse_noexec_cow_and_cachestat() {
    assert_eq!(
        dirfd::effective_uid(),
        0,
        "requires root inside unshare mount namespace"
    );
    let sb = support::unique_sandbox("vps-priv");

    // 1. 16 MiB loopback ext4 -> ENOSPC leaves live file intact + cleans partial staged.
    let (img, mnt) = (sb.join("ext4.img"), sb.join("mnt-ext4"));
    fs::create_dir_all(&mnt).unwrap();
    fs::File::create(&img)
        .unwrap()
        .set_len(16 * 1024 * 1024)
        .unwrap();
    run_ok("mkfs.ext4", &["-q", "-F", img.to_str().unwrap()]);
    let (is, ms) = (img.to_str().unwrap(), mnt.to_str().unwrap());
    run_ok("mount", &["-o", "loop", is, ms]);
    let live = mnt.join("App.AppImage");
    fs::write(&live, b"v1-intact-on-enospc").unwrap();
    let mut f = fs::File::create(mnt.join("fill.bin")).unwrap();
    let chunk = vec![0x5Au8; 256 * 1024];
    while f.write_all(&chunk).is_ok() {}
    drop(f);
    let big = sb.join("big.bin");
    fs::write(&big, vec![0xAAu8; 2 * 1024 * 1024]).unwrap();
    let dst_new = mnt.join("new.AppImage");
    assert!(
        LinuxCloner::new()
            .copy_path_or_reflink(&big, &dst_new, None)
            .is_err()
    );
    assert!(!dst_new.exists() && fs::read(&live).unwrap() == b"v1-intact-on-enospc");
    run_ok("umount", &[mnt.to_str().unwrap()]);

    // 2. EROFS ro-bind mount -> check_writable rejects cleanly.
    let (ro_src, ro_mnt) = (sb.join("ro-src"), sb.join("ro-mnt"));
    fs::create_dir_all(&ro_src).unwrap();
    fs::create_dir_all(&ro_mnt).unwrap();
    fs::write(ro_src.join("App.AppImage"), b"ro").unwrap();
    run_ok(
        "mount",
        &["--bind", ro_src.to_str().unwrap(), ro_mnt.to_str().unwrap()],
    );
    run_ok(
        "mount",
        &["-o", "remount,ro,bind", ro_mnt.to_str().unwrap()],
    );
    assert!(appimage::check_writable(&ro_mnt.join("App.AppImage")).is_err());
    run_ok("umount", &[ro_mnt.to_str().unwrap()]);

    // 3. noexec tmpfs -> path_is_noexec == true.
    let nx = sb.join("noexec-mnt");
    fs::create_dir_all(&nx).unwrap();
    let nxs = nx.to_str().unwrap();
    run_ok(
        "mount",
        &["-t", "tmpfs", "-o", "noexec,size=4m", "tmpfs", nxs],
    );
    assert!(dirfd::path_is_noexec(&nx));
    run_ok("umount", &[nxs]);

    // 4. Type-2 ELF64 + SquashFS `hsqs` validation + masked /dev/fuse check.
    let type2 = sb.join("type2.AppImage");
    let mut ehdr = [0u8; 64];
    ehdr[0..6].copy_from_slice(b"\x7fELF\x02\x01");
    let mach: u16 = if cfg!(target_arch = "x86_64") {
        62
    } else {
        183
    };
    ehdr[18..20].copy_from_slice(&mach.to_le_bytes());
    let mut blob = ehdr.to_vec();
    blob.extend_from_slice(b"hsqs");
    blob.extend_from_slice(&[0u8; 64]);
    fs::write(&type2, &blob).unwrap();
    appimage::validate_appimage_header(&type2).unwrap();
    if Path::new("/dev/fuse").exists() {
        run_ok("mount", &["--bind", "/dev/null", "/dev/fuse"]);
        assert!(!appimage::has_usable_fuse());
        run_ok("umount", &["/dev/fuse"]);
    }

    // 5. cachestat(2) residency check after fadvise_willneed.
    let cf = sb.join("cachestat.bin");
    fs::write(&cf, vec![0x42u8; 256 * 1024]).unwrap();
    let file = fs::File::open(&cf).unwrap();
    dirfd::fadvise_willneed(&file, 0, 256 * 1024);
    let range = [0u64, 256 * 1024];
    let mut cs = [0u64; 5];
    // SAFETY: Linux >= 6.5 `SYS_cachestat` (451) takes `(fd, &cachestat_range, &mut cachestat, 0)`.
    if unsafe { libc::syscall(451, file.as_raw_fd(), range.as_ptr(), cs.as_mut_ptr(), 0u32) } == 0 {
        assert!(cs[0] > 0, "expected resident pages after fadvise_willneed");
    }

    // 6. 10,000-iteration TOCTOU stress.
    run_toctou_race(&sb, 0, 10_000);
    fs::remove_dir_all(&sb).ok();
}
