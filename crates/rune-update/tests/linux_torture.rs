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
use rune_update::linux::receipt::{StagedKind, StagedLinux, StagedMeta};
use rune_update::linux::unpacked::{INSTALL_SCHEMA, InstallReceipt, UNPACKED_SUBDIR};
use rune_update::linux::xdg::XdgPaths;
use rune_update::linux::{LinuxUpdateConfig, appimage, delta, receipt, spawn, unpacked, xdg};
use rune_update::model::BuildChannel;
use rune_update::store::{MemoryUpdateStore, UpdateStore as _};
use rune_update::tx::linux::{
    FAULT_SWAP_EXCHANGE, FAULT_SWAP_HARDLINK_BACKUP, FAULT_SWAP_THREE_STEP_PLACE_NEW,
    verify_ready_receipt,
};
use rune_update::tx::{BundleTx, InstallLock, TxState};

use support::probe_builder::{ProbeSpec, stamp_probe_binary};
use support::proc_inspect::{kill_and_reap, wait_child_timeout};

fn probe_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_rune-update-probe"))
}

fn spec<'a>(app: &'a str, version: &'a str, mode: &'a str) -> ProbeSpec<'a> {
    ProbeSpec {
        app,
        version,
        mode,
        ..ProbeSpec::default()
    }
}

fn fast_plan() -> FaultPlan {
    let mut p = FaultPlan::default();
    p.timeouts = Timeouts {
        exit_wait_ms: 800,
        main_timeout_ms: 350,
        first_frame_ms: 350,
        fallback_survival_ms: 150,
    };
    p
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

fn mk_dir(p: &Path, m: u32) {
    fs::create_dir_all(p).unwrap();
    fs::set_permissions(p, Permissions::from_mode(m)).unwrap();
}

fn mk_unpacked(root: &Path, pkg: &str, sp: &ProbeSpec<'_>) {
    stamp_probe_binary(&probe_bin(), &root.join("bin").join(pkg), sp).unwrap();
    unpacked::write_install_receipt(
        root,
        &InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel: "dev".into(),
            installed_at: 1,
            xdg_registered: false,
            installed_icons: vec![],
        },
    )
    .unwrap();
}

fn write_ready(u: &Path, sha: &str, kind: StagedKind, payload: &str, m: StagedMeta, rdir: &Path) {
    let dir = rdir.file_name().unwrap().to_str().unwrap().to_owned();
    let rec = StagedLinux {
        kind,
        version: "2.0.0".into(),
        sha256: sha.into(),
        dir,
        payload: payload.into(),
        root: None,
        channel: None,
        dev: m.dev,
        ino: m.ino,
        size: m.size,
        ctime_nsec: m.ctime_nsec,
        needs_extract_and_run: false,
    };
    receipt::write_staged_receipt(u, &rec).unwrap();
}

fn spawn_exe_sleeper(exe: &Path, ms: u64) -> Child {
    let mut c = Command::new(exe);
    c.args(["--grandchild-sleep", &ms.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    support::retry_on_text_busy(|| c.spawn()).unwrap()
}

fn wait_timing(updates: &Path, timeout: Duration) -> rune_json::Value {
    let p = updates.join("apply-timing.json");
    let start = now();
    while now().saturating_duration_since(start) < timeout {
        if let Ok(t) = fs::read_to_string(&p)
            && let Ok(v) = rune_json::parse_owned(&t)
        {
            return v;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out: {}", p.display());
}

fn ver_of(bin: &Path) -> String {
    let out = support::retry_on_text_busy(|| Command::new(bin).arg("--version").output()).unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct HandoffRun {
    res: Result<(), String>,
    dest: PathBuf,
    updates: PathBuf,
    ready_dir: PathBuf,
    old_parent: Child,
}

fn prep_unpacked(
    sb: &Path,
    v2_mode: &str,
) -> (
    PathBuf,
    PathBuf,
    PathBuf,
    PathBuf,
    StagedMeta,
    String,
    (u64, u64),
) {
    let updates = sb.join("updates");
    mk_dir(&updates, 0o700);
    let sha = "a".repeat(64);
    let ready_dir = updates.join(format!("ready-{sha}-{}-1", std::process::id()));
    mk_dir(&ready_dir, 0o700);
    let (dest, staged) = (sb.join("install"), ready_dir.join(UNPACKED_SUBDIR));
    mk_unpacked(&dest, "rune-app", &spec("rune-app", "1.0.0", "happy"));
    mk_unpacked(&staged, "rune-app", &spec("rune-app", "2.0.0", v2_mode));
    let meta = receipt::stat_staged_unpacked_bin(&ready_dir, UNPACKED_SUBDIR, "rune-app").unwrap();
    write_ready(
        &updates,
        &sha,
        StagedKind::Unpacked,
        UNPACKED_SUBDIR,
        meta,
        &ready_dir,
    );
    let pid_id = dirfd::check_parent_dir(sb, dirfd::effective_uid()).unwrap();
    (dest, updates, ready_dir, staged, meta, sha, pid_id)
}

fn run_handoff(
    sb: &Path,
    is_unp: bool,
    mode: &str,
    plan: FaultPlan,
    rel: bool,
    ms: u64,
) -> HandoffRun {
    let (dest, updates, ready_dir, staged, meta, sha, pid_id, bin_opt) = if is_unp {
        let (d, u, r, s, m, sh, p) = prep_unpacked(sb, mode);
        (d, u, r, s, m, sh, p, Some("rune-app"))
    } else {
        let (u, sh) = (sb.join("updates"), "b".repeat(64));
        let r = u.join(format!("ready-{sh}-{}-1", std::process::id()));
        mk_dir(&u, 0o700);
        mk_dir(&r, 0o700);
        let (d, s, pb) = (
            sb.join("Demo.AppImage"),
            r.join("update.AppImage"),
            probe_bin(),
        );
        stamp_probe_binary(&pb, &d, &spec("rune-app", "1.0.0", "happy")).unwrap();
        stamp_probe_binary(&pb, &s, &spec("rune-app", "2.0.0", mode)).unwrap();
        let m = receipt::stat_staged_payload(&r, "update.AppImage").unwrap();
        write_ready(&u, &sh, StagedKind::AppImage, "update.AppImage", m, &r);
        (
            d,
            u,
            r,
            s,
            m,
            sh,
            dirfd::check_parent_dir(sb, dirfd::effective_uid()).unwrap(),
            None,
        )
    };
    let cfg = test_cfg("rune-app", "1.0.0");
    let mut old_parent = spawn_exe_sleeper(&probe_bin(), ms);
    let pb = probe_bin();
    let res = with_fault_plan(plan, || {
        spawn::spawn_supervisor_with_exe(
            &pb,
            old_parent.id(),
            &dest,
            &staged,
            &ready_dir,
            pid_id,
            meta,
            "2.0.0",
            &sha,
            &updates,
            rel,
            false,
            bin_opt,
            &[],
            &cfg,
        )
    });
    if rel && res.is_ok() {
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
    assert_eq!(timing["ok"].as_bool(), Some(true), "{timing:?}");
    assert_eq!(timing["swapped_via"].as_str(), Some("dir_rename_exchange"));
    assert_eq!(timing["launched_via"].as_str(), Some("direct_overlapped"));
    assert_eq!(ver_of(&r.dest.join("bin/rune-app")), "rune-app 2.0.0 (dev)");
    assert!(!r.ready_dir.exists() && receipt::read_staged_receipt(&r.updates).is_none());
    assert_eq!(
        receipt::read_installed_receipt(&r.updates).unwrap().version,
        "2.0.0"
    );
    // Default `platform()` / `make_platform()` without a feed returns `None` consistently across
    // OSes instead of returning a half-wired backend that errors or silently lies UpToDate.
    let pcfg = test_cfg("rune-app", "2.0.0")
        .updater
        .with_updates_dir(&r.updates);
    let installed_exe = r.dest.join("bin/rune-app");
    assert!(rune_update::linux::platform(&installed_exe, &pcfg).is_none());
    assert!(rune_update::platform::make_platform(&installed_exe, &pcfg).is_none());
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_overlapped_mgr_appimage_swap_and_three_fallbacks() {
    let sb = support::unique_sandbox("mgr-appimage");
    let f2: &[&str] = &[FAULT_SWAP_EXCHANGE, FAULT_SWAP_HARDLINK_BACKUP];
    let cases: [(&str, &[&str], &str); 3] = [
        ("exchange", &[], "rename_exchange"),
        ("linkat", &[FAULT_SWAP_EXCHANGE], "linkat_renameat"),
        ("copybak", f2, "copy_backup_renameat"),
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
    // Blocker 3: reject identical path and hardlinked live/staged sharing (st_dev, st_ino).
    let same_dir = sb.join("same-ino");
    fs::create_dir_all(&same_dir).unwrap();
    let same_live = same_dir.join("App.AppImage");
    let same_hard = same_dir.join("Hard.AppImage");
    fs::write(&same_live, b"keep-me").unwrap();
    fs::hard_link(&same_live, &same_hard).unwrap();
    for bad in [&same_live, &same_hard] {
        let mut tx = BundleTx::new(&same_live);
        tx.acquire_lock(false).unwrap();
        assert!(tx.swap(bad).is_err());
    }
    assert_eq!(fs::read(&same_live).unwrap(), b"keep-me");

    let mut r = run_handoff(&sb, false, "fuse_mount_fail", fast_plan(), true, 5000);
    kill_and_reap(&mut r.old_parent);
    assert!(r.res.is_ok(), "{:?}", r.res);
    let timing = wait_timing(&r.updates, Duration::from_secs(4));
    assert_eq!(timing["ok"].as_bool(), Some(true));
    assert!(timing["marks_delta_us"]["helper.spawned_extract_retry"].as_u64().is_some());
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
    assert_eq!(timing["ok"].as_bool(), Some(true));
    assert_eq!(timing["swapped_via"].as_str(), Some("dir_three_step_renameat"));
    assert_eq!(ver_of(&r.dest.join("bin/rune-app")), "rune-app 2.0.0 (dev)");

    let sub_fail = sb.join("fail");
    fs::create_dir_all(&sub_fail).unwrap();
    let p1 = fail_rule(fast_plan(), FAULT_SWAP_EXCHANGE, "enosys");
    let p_fail = fail_rule(p1, FAULT_SWAP_THREE_STEP_PLACE_NEW, "eio");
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
        assert_eq!(timing["ok"].as_bool(), Some(false));
        assert!(timing["marks_delta_us"]["helper.rolled_back"].as_u64().is_some());
        assert_eq!(ver_of(&r.dest.join("bin/rune-app")), "rune-app 1.0.0 (dev)");
        assert!(!r.ready_dir.exists() && receipt::take_apply_failure(&r.updates).is_some());
    }

    let bad = sb.join("corrupt.bin");
    fs::write(&bad, b"not-an-elf").unwrap();
    assert!(appimage::validate_elf64_host_header(&bad, "corrupt").is_err());
    let wa = sb.join("wrong-arch.AppImage");
    fs::write(
        &wa,
        elf64_stub(
            if cfg!(target_arch = "x86_64") {
                183
            } else {
                62
            },
            b"",
        ),
    )
    .unwrap();
    assert!(appimage::validate_appimage_header(&wa).is_err());
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_parent_ctrl_pipe_early_drop_completes_rollback_cleanly() {
    let sb = support::unique_sandbox("ctrl-drop");
    let (dest, updates, ready_dir, _, meta, sha, parent_id) = prep_unpacked(&sb, "hang_before_m");
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: valid 2-element array for pipe2.
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    let (ctrl_r, ctrl_w) = (fds[0], fds[1]);
    let args = LinuxApplyArgs {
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
    let mut cmd = Command::new(probe_bin());
    cmd.args(build_linux_apply_argv(&args));
    cmd.stdin(Stdio::null())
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
    let mut sup = support::retry_on_text_busy(|| cmd.spawn()).unwrap();
    // SAFETY: closing ctrl_w then ctrl_r signals POLLHUP to supervisor.
    unsafe {
        libc::close(ctrl_w);
        std::thread::sleep(Duration::from_millis(60));
        libc::close(ctrl_r);
    }
    let sup_st = wait_child_timeout(&mut sup, Duration::from_secs(4))
        .unwrap()
        .unwrap();
    assert!(!sup_st.success());
    let tm = wait_timing(&updates, Duration::from_secs(2));
    assert!(tm["marks_delta_us"]["helper.rolled_back"].as_u64().is_some());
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
        assert_eq!(timing["ok"].as_bool(), Some(false), "{name}: {timing:?}");
        assert!(timing["marks_delta_us"]["helper.rolled_back"].as_u64().is_some());
        assert_eq!(ver_of(&r.dest.join("bin/rune-app")), "rune-app 1.0.0 (dev)");
        assert!(receipt::take_apply_failure(&r.updates).is_some());
        assert_logged_child_esrch(&r.updates);
    }

    let gdir = sb.join("grandchild");
    fs::create_dir_all(&gdir).unwrap();
    let t0 = now();
    let mut rg = run_unpacked(&gdir, "leak_fd_grandchild", fast_plan(), true, 5000);
    kill_and_reap(&mut rg.old_parent);
    assert!(rg.res.is_ok());
    assert_eq!(wait_timing(&rg.updates, Duration::from_secs(4))["ok"].as_bool(), Some(true));
    assert!(now().saturating_duration_since(t0) < Duration::from_millis(350));
    assert_eq!(
        ver_of(&rg.dest.join("bin/rune-app")),
        "rune-app 2.0.0 (dev)"
    );
    // After the 400ms grandchild exits, the entire replacement process group must be ESRCH.
    std::thread::sleep(Duration::from_millis(450));
    assert_logged_child_esrch(&rg.updates);
    fs::remove_dir_all(&sb).ok();
}
#[test]
fn linux_rollback_rename_failure_retains_stage_and_records_error() {
    let sb = support::unique_sandbox("rollback-fail");
    let plan = fast_plan().with_rule(FaultSite::RollbackFail, FaultAction::Fail("erofs".into()));
    let mut r = run_unpacked(&sb, "crash_before_m", plan, true, 100);
    kill_and_reap(&mut r.old_parent);
    assert!(r.res.is_err());
    assert_eq!(wait_timing(&r.updates, Duration::from_secs(3))["ok"].as_bool(), Some(false));
    assert!(r.ready_dir.exists());
    assert!(
        receipt::take_apply_failure(&r.updates)
            .unwrap()
            .contains("rollback failed")
    );
    // Blocker 1: InstallLock held by another updater blocks concurrent swap & preserves stage.
    let ldir = sb.join("lock-contend");
    fs::create_dir_all(&ldir).unwrap();
    let held = InstallLock::acquire(&ldir.join("install"), false).unwrap();
    let mut rl = run_unpacked(&ldir, "happy", fast_plan(), true, 200);
    kill_and_reap(&mut rl.old_parent);
    assert!(rl.res.is_err() && rl.ready_dir.exists());
    assert!(
        receipt::take_apply_failure(&rl.updates)
            .unwrap()
            .contains("install lock")
    );
    assert_eq!(
        ver_of(&rl.dest.join("bin/rune-app")),
        "rune-app 1.0.0 (dev)"
    );
    drop(held);
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_install_on_quit_receipt_promotion_and_external_invalidation() {
    let sb = support::unique_sandbox("install-on-quit");
    let mut r = run_unpacked(&sb, "happy", fast_plan(), false, 60);
    assert!(r.res.is_ok());
    wait_child_timeout(&mut r.old_parent, Duration::from_secs(2)).ok();
    let timing = wait_timing(&r.updates, Duration::from_secs(4));
    assert_eq!(timing["ok"].as_bool(), Some(true));
    assert_eq!(timing["relaunch"].as_bool(), Some(false));
    assert!(!r.ready_dir.exists());

    let bin = r.dest.join("bin/rune-app");
    assert_eq!(ver_of(&bin), "rune-app 2.0.0 (dev)");
    let store = MemoryUpdateStore::default();
    receipt::sync_installed_receipt(&r.updates, &bin, "2.0.0", &store);
    assert_eq!(
        store.load().unwrap().installed_release.unwrap().version,
        "2.0.0"
    );

    let tmp = r.dest.join("bin/rune-app.ext");
    fs::copy(&bin, &tmp).unwrap();
    fs::rename(&tmp, &bin).unwrap();
    receipt::sync_installed_receipt(&r.updates, &bin, "2.0.0", &store);
    assert!(receipt::read_installed_receipt(&r.updates).is_none());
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

    for (fault, mode_ov, want_m, want_cfr_off) in [
        ("ficlone", None, CopyMethod::CopyFileRange, false),
        ("both", Some(0o4777), CopyMethod::ReadWrite, true),
    ] {
        let (cl, dst) = (LinuxCloner::new(), sb.join(format!("dst-{fault}.bin")));
        let plan = fail_rule(FaultPlan::default(), FAULT_LINUX_CLONE, fault);
        let out = with_fault_plan(plan, || cl.copy_path_or_reflink(&src, &dst, mode_ov)).unwrap();
        assert!(cl.ficlone_disabled() && cl.cfr_disabled() == want_cfr_off && out.method == want_m);
        assert_eq!(fs::metadata(&dst).unwrap().mode() & 0o7777, 0o755);
    }

    let ready = sb.join("ready-base");
    mk_dir(&ready, 0o700);
    let base_img = ready.join("update.AppImage");
    fs::write(&base_img, &payload).unwrap();
    let before = receipt::stat_staged_payload(&ready, "update.AppImage").unwrap();
    let before_nlink = fs::symlink_metadata(&base_img).unwrap().nlink();

    let ephem = sb.join("delta-base");
    mk_dir(&ephem, 0o700);
    let dl_cloner = LinuxCloner::new();
    dl_cloner
        .copy_path_or_reflink(
            &base_img,
            &ephem.join(delta::APPIMAGE_DELTA_ENTRY),
            Some(0o600),
        )
        .unwrap();
    #[cfg(feature = "diff")]
    {
        use rune_update::delta as d;
        let [v2_dir, out_dir] = ["v2-src", "delta-out"].map(|n| sb.join(n));
        mk_dir(&v2_dir, 0o700);
        mk_dir(&out_dir, 0o700);
        let mut v2_bytes = payload.clone();
        v2_bytes[4096..4112].copy_from_slice(b"RUNE-DELTA-PATCH");
        fs::write(v2_dir.join(delta::APPIMAGE_DELTA_ENTRY), &v2_bytes).unwrap();
        let pf = sb.join("app.rnpatch");
        d::create_patch(&ephem, &v2_dir, &pf, &d::DiffOptions::default()).unwrap();
        let hook: d::CloneFileFn<'_> = &|s, dst, m| dl_cloner.try_clone_for_delta(s, dst, m);
        let hooks = d::ApplyHooks {
            clone_file: Some(hook),
            on_progress: None,
        };
        let f = fs::File::open(&pf).unwrap();
        d::apply_patch_reader_with(&ephem, f, &out_dir, None, None, hooks).unwrap();
        assert_eq!(
            fs::read(out_dir.join(delta::APPIMAGE_DELTA_ENTRY)).unwrap(),
            v2_bytes
        );
    }
    assert_eq!(
        before,
        receipt::stat_staged_payload(&ready, "update.AppImage").unwrap()
    );
    assert_eq!(
        fs::symlink_metadata(&base_img).unwrap().nlink(),
        before_nlink
    );
    fs::remove_dir_all(&sb).ok();
}

fn run_toctou_race(sb: &Path, uid: u32, iters: usize) {
    let [target, decoy, park] = ["race-t", "race-d", "race-p"].map(|n| sb.join(n));
    mk_dir(&target, 0o700);
    mk_dir(&decoy, 0o700);
    fs::write(target.join("k"), b"real").unwrap();
    fs::write(decoy.join("k"), b"decoy").unwrap();
    let orig_id = dirfd::check_parent_dir(&target, uid).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = Arc::clone(&stop);
    let [t2, d2, p2] = [target.clone(), decoy.clone(), park];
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
        mk_dir(p, m);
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
    let xdg = XdgPaths::from_root(&sb);
    let cfg = test_cfg("rune-cli-test", "1.0.0")
        .with_legacy_desktop_marker("X-OpenCode-Managed=true")
        .with_legacy_desktop_prefix_key("X-OpenCode-Prefix")
        .with_user_data_sentinel("opencode.sqlite");
    let esc = xdg::quote_desktop_exec(Path::new("/opt/My App/50% $ok \"q\"\\bin")).unwrap();
    assert!(esc.contains("%%") && esc.contains("\\\\"), "escaped={esc}");
    assert!(xdg::quote_desktop_exec(Path::new("/bad/\npath")).is_err());

    let data_dir = sb.join("user-data");
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(data_dir.join("opencode.sqlite"), b"db").unwrap();
    let pb = probe_bin();
    assert!(
        unpacked::install_linux_in(&cfg, Some(&data_dir), Some(&pb), true, Some(&xdg)).is_err()
    );
    assert!(unpacked::uninstall_linux_in(&cfg, Some(&data_dir), Some(&xdg)).is_err());

    let prefix = xdg.default_install_prefix(&cfg.package_name);
    assert_eq!(
        unpacked::install_linux_in(&cfg, None, Some(&pb), true, Some(&xdg)).unwrap(),
        prefix
    );
    assert!(
        unpacked::read_install_receipt(&prefix).is_some()
            && prefix.join("bin/rune-cli-test").is_file()
    );
    let desktop = xdg
        .data_home
        .join(format!("applications/{}.desktop", cfg.wm_class));
    assert!(xdg.local_bin.join("rune-cli-test").is_symlink() && desktop.is_file());

    let legacy = sb.join("legacy.desktop");
    let pstr = prefix.display();
    fs::write(
        &legacy,
        format!("[Desktop Entry]\nName=T\nX-OpenCode-Managed=true\nX-OpenCode-Prefix={pstr}\n"),
    )
    .unwrap();
    assert!(xdg::desktop_owned_by_prefix(
        &legacy,
        &prefix,
        &cfg,
        dirfd::effective_uid()
    ));
    let body = xdg::desktop_entry_content(&prefix, &cfg).unwrap();
    assert!(body.contains("X-Rune-Managed=true"));
    assert!(body.contains("X-OpenCode-Managed=true"));
    assert!(body.contains(&format!("X-OpenCode-Prefix={pstr}")));
    assert!(
        unpacked::install_linux_in(
            &cfg,
            Some(&xdg.data_home.join("app")),
            Some(&pb),
            true,
            Some(&xdg)
        )
        .is_err()
    );

    let t0 = now();
    xdg::refresh_xdg_registration_in(
        &prefix,
        &[],
        &cfg,
        &xdg.data_home,
        Duration::from_millis(200),
    )
    .unwrap();
    assert!(now().saturating_duration_since(t0) < Duration::from_secs(2));
    unpacked::uninstall_linux_in(&cfg, None, Some(&xdg)).unwrap();
    assert!(!prefix.exists() && !desktop.exists() && !xdg.local_bin.join("rune-cli-test").exists());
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

    let mut stale = spawn_exe_sleeper(&old_gui, 5000);
    let mut cli = spawn_exe_sleeper(&sidecar, 5000);
    std::thread::sleep(Duration::from_millis(40));
    assert!(spawn::sweep_stale_siblings(0, 0, &sb.join("new"), Some(&old_gui), &cfg) >= 1);
    let exited = wait_child_timeout(&mut stale, Duration::from_secs(2)).unwrap();
    assert!(exited.is_some());
    assert!(cli.try_wait().unwrap().is_none());
    kill_and_reap(&mut cli);
    kill_and_reap(&mut stale);
    fs::remove_dir_all(&sb).ok();
}

#[test]
fn linux_env_scrub_ld_preload_whitespace_colon_and_old_appdir_cwd() {
    let sb = support::unique_sandbox("env-scrub");
    let old_ad = PathBuf::from("/tmp/.mount_RuneOld123");
    let lp = "/tmp/.mount_RuneOld123/a.so /usr/lib/keep.so:/tmp/.mount_RuneOld123/b.so\t/lib/ok.so";
    let llp = "/tmp/.mount_RuneOld123/usr/lib:/usr/local/lib";
    let base: Vec<(OsString, OsString)> = [
        ("APPIMAGE", "/opt/Old.AppImage"),
        ("TARGET_APPIMAGE", "/opt/Old.AppImage"),
        ("RUNE_UPDATE_READY_FD", "3"),
        ("OPENCODE_UPDATE_WAIT_FD", "4"),
        ("CUSTOM_LEGACY_READY_FD", "5"),
        ("XDG_ACTIVATION_TOKEN", "tok-123"),
        ("LD_LIBRARY_PATH", llp),
        ("LD_PRELOAD", lp),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v.into()))
    .collect();
    let out = scrub_appimage_env_vars(&base, Some(&old_ad), Some("CUSTOM_LEGACY"));
    let get = |k: &str| {
        out.iter()
            .find(|(ek, _)| ek == k)
            .map(|(_, v)| v.to_string_lossy().into_owned())
    };
    let gone = [
        "APPIMAGE",
        "TARGET_APPIMAGE",
        "RUNE_UPDATE_READY_FD",
        "OPENCODE_UPDATE_WAIT_FD",
        "CUSTOM_LEGACY_READY_FD",
    ];
    for g in gone {
        assert!(get(g).is_none(), "{g}");
    }
    assert_eq!(get("APPIMAGELAUNCHER_DISABLE").as_deref(), Some("1"));
    assert_eq!(get("XDG_ACTIVATION_TOKEN").as_deref(), Some("tok-123"));
    assert_eq!(get("LD_LIBRARY_PATH").as_deref(), Some("/usr/local/lib"));
    assert_eq!(
        get("LD_PRELOAD").as_deref(),
        Some("/usr/lib/keep.so:/lib/ok.so")
    );

    let no_exec = sb.join("no-x");
    mk_dir(&no_exec, 0o600);
    assert_ne!(safe_cwd(Some(&no_exec), Some(&no_exec), Some(&sb)), no_exec);
    fs::set_permissions(&no_exec, Permissions::from_mode(0o700)).ok();

    let rdir = sb.join("ready-dir");
    let pid = std::process::id();
    let rec = rune_core::handoff::ReadyReceipt::new(pid, "app.test", 12, "2.0.0");
    rec.write_in(Some(rdir.as_os_str())).unwrap().unwrap();
    let got = verify_ready_receipt(&rdir, "app.test", pid, Duration::from_millis(200)).unwrap();
    assert!(got.contains("\"bundle_id\":\"app.test\""));
    fs::remove_dir_all(&sb).ok();
}

fn assert_logged_child_esrch(updates: &Path) {
    let txt = fs::read_to_string(updates.join("apply.log")).unwrap_or_default();
    let pid: i32 = txt
        .lines()
        .rev()
        .find_map(|l| {
            l.split("spawned replacement pid ")
                .nth(1)?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .expect("spawned pid");
    // SAFETY: `kill(-pid, 0)` probes the child's isolated process group without sending a signal.
    let rc = unsafe { libc::kill(-pid, 0) };
    assert_eq!(rc, -1, "pgrp -{pid} still alive");
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

fn elf64_stub(machine: u16, tail: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; 64];
    b[0..6].copy_from_slice(b"\x7fELF\x02\x01");
    b[18..20].copy_from_slice(&machine.to_le_bytes());
    b.extend_from_slice(tail);
    b.resize(132, 0);
    b
}

fn run_ok(p: &str, a: &[&str]) {
    assert!(Command::new(p).args(a).status().unwrap().success(), "{p}");
}

/// Privileged Linux hardware/filesystem torture test run on `vps` inside `unshare --mount
/// --propagation private`: real 16 MiB loopback ext4 `ENOSPC`, `EROFS` ro-bind, `noexec` tmpfs,
/// Type-2 ELF64+SquashFS AppImage + masked `/dev/fuse`, `cachestat(2)`, and 10,000-iter TOCTOU.
#[test]
#[ignore]
fn vps_privileged_enospc_erofs_fuse_noexec_cow_and_cachestat() {
    assert_eq!(dirfd::effective_uid(), 0);
    let sb = support::unique_sandbox("vps-priv");

    // 1. 16 MiB loopback ext4: cachestat(2) DONTNEED->0 / WILLNEED->resident, then exact ENOSPC.
    let (img, mnt) = (sb.join("ext4.img"), sb.join("mnt-ext4"));
    mk_dir(&mnt, 0o700);
    fs::File::create(&img).unwrap().set_len(16 << 20).unwrap();
    let (is, ms) = (img.to_str().unwrap(), mnt.to_str().unwrap());
    run_ok("mkfs.ext4", &["-q", "-F", is]);
    run_ok("mount", &["-o", "loop", is, ms]);

    let cf = mnt.join("cachestat.bin");
    fs::write(&cf, vec![0x42u8; 256 * 1024]).unwrap();
    let cfile = fs::File::open(&cf).unwrap();
    cfile.sync_all().unwrap();
    // SAFETY: `cfile` is a valid open descriptor and `POSIX_FADV_DONTNEED` is a valid advice value.
    let fadv_rc = unsafe {
        libc::posix_fadvise(cfile.as_raw_fd(), 0, 256 * 1024, libc::POSIX_FADV_DONTNEED)
    };
    assert_eq!(
        fadv_rc,
        0,
        "posix_fadvise(DONTNEED) failed: {}",
        std::io::Error::from_raw_os_error(fadv_rc)
    );
    let nr_cache = |f: &fs::File| -> u64 {
        let (r, mut cs) = ([0u64, 256 * 1024], [0u64; 5]);
        // SAFETY: Linux >= 6.5 `SYS_cachestat` (451) reads page-cache residency for open fd.
        let rc = unsafe { libc::syscall(451, f.as_raw_fd(), r.as_ptr(), cs.as_mut_ptr(), 0u32) };
        assert_eq!(rc, 0);
        cs[0]
    };
    assert_eq!(nr_cache(&cfile), 0);
    dirfd::fadvise_willneed(&cfile, 0, 256 * 1024);
    let mut resident = 0;
    for _ in 0..20 {
        resident = nr_cache(&cfile);
        if resident > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        resident > 0,
        "expected resident pages after fadvise_willneed"
    );
    drop(cfile);
    fs::remove_file(&cf).unwrap();

    let live = mnt.join("App.AppImage");
    fs::write(&live, b"v1-intact-on-enospc").unwrap();
    let mut fill = fs::File::create(mnt.join("fill.bin")).unwrap();
    while fill.write_all(&[0x5Au8; 256 * 1024]).is_ok() {}
    drop(fill);
    let (big, dst_new) = (sb.join("big.bin"), mnt.join("new.AppImage"));
    fs::write(&big, vec![0xAAu8; 2 * 1024 * 1024]).unwrap();
    let e_spc = LinuxCloner::new()
        .copy_path_or_reflink(&big, &dst_new, None)
        .unwrap_err();
    assert_eq!(e_spc.raw_os_error(), Some(libc::ENOSPC), "{e_spc}");
    assert!(!dst_new.exists() && fs::read(&live).unwrap() == b"v1-intact-on-enospc");
    run_ok("umount", &[ms]);

    // 2. EROFS ro-bind mount -> exact EROFS errno + check_writable rejection.
    let [ro_src, ro_mnt] = ["ro-src", "ro-mnt"].map(|n| sb.join(n));
    mk_dir(&ro_src, 0o700);
    mk_dir(&ro_mnt, 0o700);
    fs::write(ro_src.join("App.AppImage"), b"ro").unwrap();
    let (rs, rm) = (ro_src.to_str().unwrap(), ro_mnt.to_str().unwrap());
    run_ok("mount", &["--bind", rs, rm]);
    run_ok("mount", &["-o", "remount,ro,bind", rm]);
    let erofs = fs::File::create(ro_mnt.join("probe")).unwrap_err();
    assert_eq!(erofs.raw_os_error(), Some(libc::EROFS), "{erofs}");
    assert!(appimage::check_writable(&ro_mnt.join("App.AppImage")).is_err());
    run_ok("umount", &[rm]);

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

    // 4. Synthetic Type-2 ELF64 + SquashFS `hsqs` header check + masked /dev/fuse check.
    let type2 = sb.join("type2.AppImage");
    let mach = if cfg!(target_arch = "x86_64") {
        62
    } else {
        183
    };
    fs::write(&type2, elf64_stub(mach, b"hsqs")).unwrap();
    appimage::validate_appimage_header(&type2).unwrap();
    if Path::new("/dev/fuse").exists() {
        run_ok("mount", &["--bind", "/dev/null", "/dev/fuse"]);
        assert!(!appimage::has_usable_fuse());
        run_ok("umount", &["/dev/fuse"]);
    }

    // 5. 10,000-iteration TOCTOU stress.
    run_toctou_race(&sb, 0, 10_000);
    fs::remove_dir_all(&sb).ok();
}
