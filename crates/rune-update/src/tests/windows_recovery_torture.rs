//! Windows plain-swap rollback retry, rollback diagnostic preservation, install-lock serialization,
//! fail-closed post-publish identity mismatch recovery, and reopen error reporting tests.

#![forbid(unsafe_code)]

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
};

use crate::apply::WindowsApplyArgs;
use crate::fault::{FaultAction, FaultPlan, FaultSite, with_fault_plan};
use crate::handoff::windows::PublishFailure;
use crate::store::ApplyFailureKind;
use crate::tx::InstallLock;
use crate::tx::windows::{
    FAULT_SWAP_THREE_STEP_PLACE_NEW, RESTORE_TRIES, is_transient_restore_err,
    publish_plain_with_status, retry_transient,
};
use crate::windows::bundle;
use crate::windows::handoff_spawn::reopen_and_record_failure;
use crate::windows::receipt::{APPLY_ERROR_FILE, ApplyLog, LEGACY_APPLY_FAILED_FILE};
use crate::windows::supervisor::{SupervisorConfig, recover_post_publish_mismatch, run_apply_args};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_sandbox(tag: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rune-update-win-recovery-{tag}-{}-{seq}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("create sandbox dir");
    dir
}

fn mk_args(root: PathBuf, staged: PathBuf, updates: PathBuf, relaunch: bool) -> WindowsApplyArgs {
    WindowsApplyArgs {
        wait: 0,
        cwd: root.clone(),
        root,
        staged,
        exe: "app.exe".to_owned(),
        version: "2.0.0".to_owned(),
        sha256: "deadbeef".to_owned(),
        updates,
        relaunch,
        rest: Vec::new(),
    }
}

#[test]
fn plain_swap_restore_retries_transient_errors_and_stops_on_permanent() {
    assert!(is_transient_restore_err(&io::Error::from_raw_os_error(
        ERROR_SHARING_VIOLATION as i32
    )));
    assert!(is_transient_restore_err(&io::Error::from_raw_os_error(
        ERROR_LOCK_VIOLATION as i32
    )));
    assert!(is_transient_restore_err(&io::Error::from_raw_os_error(
        ERROR_ACCESS_DENIED as i32
    )));
    assert!(is_transient_restore_err(&io::Error::new(
        io::ErrorKind::PermissionDenied,
        "transient av hold"
    )));
    assert!(!is_transient_restore_err(&io::Error::new(
        io::ErrorKind::NotFound,
        "missing previous dir"
    )));
    assert!(!is_transient_restore_err(&io::Error::other("io failure")));

    let mut calls = 0usize;
    let mut sleeps: Vec<Duration> = Vec::new();
    let res = retry_transient(
        RESTORE_TRIES,
        is_transient_restore_err,
        || {
            calls += 1;
            match calls {
                1 => Err(io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION as i32)),
                2 => Err(io::Error::from_raw_os_error(ERROR_LOCK_VIOLATION as i32)),
                3 => Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32)),
                4 => Err(io::Error::new(io::ErrorKind::PermissionDenied, "indexer")),
                _ => Ok(()),
            }
        },
        |d| sleeps.push(d),
    );
    assert!(res.is_ok());
    assert_eq!(calls, 5);
    assert_eq!(sleeps.len(), 4);

    let mut perm_calls = 0usize;
    let mut perm_sleeps = 0usize;
    let perm_err = retry_transient(
        RESTORE_TRIES,
        is_transient_restore_err,
        || {
            perm_calls += 1;
            Err::<(), _>(io::Error::new(io::ErrorKind::NotFound, "gone"))
        },
        |_| perm_sleeps += 1,
    )
    .unwrap_err();
    assert_eq!(perm_err.kind(), io::ErrorKind::NotFound);
    assert_eq!(perm_calls, 1);
    assert_eq!(perm_sleeps, 0);

    let mut exhaust_calls = 0usize;
    let mut exhaust_sleeps = 0usize;
    let exhaust_err = retry_transient(
        RESTORE_TRIES,
        is_transient_restore_err,
        || {
            exhaust_calls += 1;
            Err::<(), _>(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "still held",
            ))
        },
        |_| exhaust_sleeps += 1,
    )
    .unwrap_err();
    assert_eq!(exhaust_err.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(exhaust_calls, RESTORE_TRIES);
    assert_eq!(exhaust_sleeps, RESTORE_TRIES - 1);
}

#[test]
fn publish_plain_with_status_retries_restore_and_preserves_rollback_diagnostics() {
    let sandbox = temp_sandbox("plain-swap");

    // 1. Transient sharing violation during RestoreOld retries and restores root cleanly.
    let root_ok = sandbox.join("install-ok");
    let stage_ok = sandbox.join("stage-ok");
    let prev_ok = sandbox.join("prev-ok");
    std::fs::create_dir_all(&root_ok).unwrap();
    std::fs::create_dir_all(&stage_ok).unwrap();
    std::fs::write(root_ok.join("app.exe"), b"v1-good").unwrap();
    std::fs::write(stage_ok.join("app.exe"), b"v2-new").unwrap();

    let retry_plan = FaultPlan::default()
        .with_rule(
            FaultSite::Custom(FAULT_SWAP_THREE_STEP_PLACE_NEW.to_owned()),
            FaultAction::Fail("simulated place error".into()),
        )
        .with_rule(
            FaultSite::RollbackFail,
            FaultAction::RetryThenSucceed { attempts: 2 },
        );
    let (err, status) = with_fault_plan(retry_plan, || {
        publish_plain_with_status(&root_ok, &stage_ok, &prev_ok)
    })
    .unwrap_err();
    assert_eq!(status, PublishFailure::Restored);
    assert!(
        err.to_string().contains("simulated place error"),
        "err: {err}"
    );
    assert_eq!(std::fs::read(root_ok.join("app.exe")).unwrap(), b"v1-good");
    assert!(!prev_ok.exists());

    // 2. Permanent rollback failure preserves last_io.kind(), original error, rollback error, and
    //    the path where the displaced previous bundle remains on disk.
    let root_fail = sandbox.join("install-fail");
    let missing_stage = sandbox.join("missing-stage");
    let prev_fail = sandbox.join("prev-fail");
    std::fs::create_dir_all(&root_fail).unwrap();
    std::fs::write(root_fail.join("app.exe"), b"v1-displaced").unwrap();

    let fail_plan = FaultPlan::default().with_rule(
        FaultSite::RollbackFail,
        FaultAction::Fail("rollback blocked by scanner".into()),
    );
    let (err, status) = with_fault_plan(fail_plan, || {
        publish_plain_with_status(&root_fail, &missing_stage, &prev_fail)
    })
    .unwrap_err();
    assert_eq!(status, PublishFailure::Unrestored);
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    let msg = err.to_string();
    let (orig, detail) = msg
        .split_once("; rollback also failed (")
        .expect("rollback diagnostic separator");
    assert!(!orig.is_empty(), "original place error missing: {msg}");
    assert!(
        detail.contains("rollback blocked by scanner"),
        "rollback error missing: {msg}"
    );
    assert!(
        detail.contains(&prev_fail.display().to_string()),
        "previous bundle path missing: {msg}"
    );
    assert!(!root_fail.exists());
    assert_eq!(
        std::fs::read(prev_fail.join("app.exe")).unwrap(),
        b"v1-displaced"
    );

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn supervisor_post_publish_mismatch_verifies_rollback_and_refuses_unverified_relaunch() {
    let sandbox = temp_sandbox("post-publish-mismatch");
    let updates = sandbox.join("updates");
    let log = ApplyLog::new(&updates);

    // 1. Verified prior install restored from old_dir; relaunch=true marks Restored + relaunch.
    let root1 = sandbox.join("app1");
    let old1 = sandbox.join(".app1.old-1");
    let staged1 = sandbox.join(".app1.ready-v2");
    std::fs::create_dir_all(&root1).unwrap();
    std::fs::create_dir_all(&old1).unwrap();
    std::fs::write(root1.join("app.exe"), b"v2-mismatched").unwrap();
    std::fs::write(old1.join("app.exe"), b"v1-prior").unwrap();
    let prior_id1 = bundle::identify(&old1, "app.exe", None).expect("identify prior1");
    let args1 = mk_args(root1.clone(), staged1, updates.clone(), true);
    let rec1 = recover_post_publish_mismatch(&args1, &old1, None, Some(&prior_id1), None, &log);
    assert_eq!(rec1.status, PublishFailure::Restored);
    assert_eq!(rec1.kind, ApplyFailureKind::VerificationFailed);
    assert!(rec1.relaunch_verified);
    assert_eq!(std::fs::read(root1.join("app.exe")).unwrap(), b"v1-prior");
    assert!(!old1.exists());

    // 2. Corrupt/tampered rollback fails prior identity verification -> Unrestored, NO relaunch.
    let root2 = sandbox.join("app2");
    let old2 = sandbox.join(".app2.old-2");
    let staged2 = sandbox.join(".app2.ready-v2");
    let prior_ref = sandbox.join("prior-ref");
    std::fs::create_dir_all(&root2).unwrap();
    std::fs::create_dir_all(&old2).unwrap();
    std::fs::create_dir_all(&prior_ref).unwrap();
    std::fs::write(prior_ref.join("app.exe"), b"v1-prior").unwrap();
    let prior_id2 = bundle::identify(&prior_ref, "app.exe", None).expect("identify prior2");
    std::fs::write(root2.join("app.exe"), b"v2-mismatched").unwrap();
    std::fs::write(old2.join("app.exe"), b"v1-corrupted-different-len").unwrap();
    let args2 = mk_args(root2, staged2, updates.clone(), true);
    let rec2 = recover_post_publish_mismatch(&args2, &old2, None, Some(&prior_id2), None, &log);
    assert_eq!(rec2.status, PublishFailure::Unrestored);
    assert_eq!(rec2.kind, ApplyFailureKind::RollbackFailed);
    assert!(!rec2.relaunch_verified);

    // 3. When old_dir is missing while an unverified binary sits at root -> Unrestored, NO relaunch.
    let root3 = sandbox.join("app3");
    let old3 = sandbox.join(".app3.old-3");
    let staged3 = sandbox.join(".app3.ready-v2");
    std::fs::create_dir_all(&root3).unwrap();
    std::fs::write(root3.join("app.exe"), b"v3-unverified").unwrap();
    let args3 = mk_args(root3.clone(), staged3, updates.clone(), true);
    let rec3 = recover_post_publish_mismatch(&args3, &old3, None, Some(&prior_id1), None, &log);
    assert_eq!(rec3.status, PublishFailure::Unrestored);
    assert_eq!(rec3.kind, ApplyFailureKind::RollbackFailed);
    assert!(!rec3.relaunch_verified);
    assert_eq!(
        std::fs::read(root3.join("app.exe")).unwrap(),
        b"v3-unverified"
    );

    // 4. Without a recorded prior_id, rollback cannot be verified -> Unrestored, NO relaunch.
    let root4 = sandbox.join("app4");
    let old4 = sandbox.join(".app4.old-4");
    let staged4 = sandbox.join(".app4.ready-v2");
    std::fs::create_dir_all(&root4).unwrap();
    std::fs::create_dir_all(&old4).unwrap();
    std::fs::write(root4.join("app.exe"), b"v2-mismatched").unwrap();
    std::fs::write(old4.join("app.exe"), b"v1-unknown").unwrap();
    let args4 = mk_args(root4, staged4, updates.clone(), true);
    let rec4 = recover_post_publish_mismatch(&args4, &old4, None, None, None, &log);
    assert_eq!(rec4.status, PublishFailure::Unrestored);
    assert_eq!(rec4.kind, ApplyFailureKind::RollbackFailed);
    assert!(!rec4.relaunch_verified);

    // 5. Quit-only (relaunch=false) restores verified prior install without requesting relaunch.
    let root5 = sandbox.join("app5");
    let old5 = sandbox.join(".app5.old-5");
    let staged5 = sandbox.join(".app5.ready-v2");
    std::fs::create_dir_all(&root5).unwrap();
    std::fs::create_dir_all(&old5).unwrap();
    std::fs::write(root5.join("app.exe"), b"v2-mismatched").unwrap();
    std::fs::write(old5.join("app.exe"), b"v1-prior").unwrap();
    let prior_id5 = bundle::identify(&old5, "app.exe", None).expect("identify prior5");
    let args5 = mk_args(root5.clone(), staged5, updates.clone(), false);
    let rec5 = recover_post_publish_mismatch(&args5, &old5, None, Some(&prior_id5), None, &log);
    assert_eq!(rec5.status, PublishFailure::Restored);
    assert_eq!(rec5.kind, ApplyFailureKind::VerificationFailed);
    assert!(!rec5.relaunch_verified);
    assert_eq!(std::fs::read(root5.join("app.exe")).unwrap(), b"v1-prior");

    let apply_log = std::fs::read_to_string(updates.join("apply.log")).unwrap();
    assert!(
        apply_log.contains("rollback restored verified previous install after identity mismatch")
    );
    assert!(apply_log.contains("restored bundle failed prior identity verification"));
    assert!(apply_log.contains("refusing to relaunch unverified install after rollback failure"));

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn supervisor_publish_respects_install_lock_and_records_reopen_failure() {
    let sandbox = temp_sandbox("lock-and-reopen");
    let root = sandbox.join("app");
    let staged = sandbox.join(".app.ready-v2");
    let updates = sandbox.join("updates");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(root.join("app.exe"), b"v1-live").unwrap();
    std::fs::write(staged.join("app.exe"), b"v2-staged").unwrap();

    // 1. Holding InstallLock blocks supervisor publish before mutating root or staged AND
    //    suppresses reopen even when relaunch=true so we never launch a half-swapped install.
    let held = InstallLock::acquire(&root, false).expect("acquire install lock");
    let args = mk_args(root.clone(), staged.clone(), updates.clone(), true);
    assert_eq!(run_apply_args(&args, &SupervisorConfig::default()), 1);
    assert_eq!(std::fs::read(root.join("app.exe")).unwrap(), b"v1-live");
    assert_eq!(std::fs::read(staged.join("app.exe")).unwrap(), b"v2-staged");
    let lock_log = std::fs::read_to_string(updates.join("apply.log")).unwrap();
    assert!(lock_log.contains("install lock busy or unavailable"));
    assert!(
        !lock_log.contains("started ") && !lock_log.contains("reopening previous install failed:"),
        "lock contention must suppress reopen even with relaunch=true: {lock_log}"
    );
    let lock_err = std::fs::read_to_string(updates.join(APPLY_ERROR_FILE)).unwrap();
    assert!(lock_err.contains("install lock busy or unavailable"));
    assert!(!lock_err.contains("relaunch failed"));
    drop(held);

    // 2. Failing to reopen logs and persists the spawn error instead of discarding it.
    let updates2 = sandbox.join("updates-reopen");
    let log2 = ApplyLog::new(&updates2);
    let missing_root = sandbox.join("missing-install");
    let args_bad = mk_args(missing_root, staged, updates2.clone(), true);
    reopen_and_record_failure(
        &args_bad,
        Some("deadbeef"),
        ApplyFailureKind::VerificationFailed,
        "publish verification failed",
        true,
        &log2,
    );
    let reopen_log = std::fs::read_to_string(updates2.join("apply.log")).unwrap();
    assert!(reopen_log.contains("reopening previous install failed:"));
    let err_json = std::fs::read_to_string(updates2.join(APPLY_ERROR_FILE)).unwrap();
    let legacy_json = std::fs::read_to_string(updates2.join(LEGACY_APPLY_FAILED_FILE)).unwrap();
    assert!(err_json.contains("publish verification failed; relaunch failed:"));
    assert!(legacy_json.contains("publish verification failed; relaunch failed:"));

    std::fs::remove_dir_all(&sandbox).ok();
}

fn pin_dir_handle(dir: &std::path::Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .expect("pin Win32 directory handle")
}

#[test]
fn inplace_mid_populate_lifo_rollback_and_hard_kill_repair_interrupted() {
    use crate::store::MemoryUpdateStore;
    use crate::tx::windows::{
        FAULT_WIN_INPLACE_MID_POPULATE, is_dir_hold_error, publish_inplace,
    };
    use crate::windows::{beside, plain, receipt};

    let sandbox = temp_sandbox("inplace-lifo-repair");
    let root = sandbox.join("PinApp");
    let staged = beside(&root, &format!("ready-{}-1-1", "a".repeat(64)));
    let old_dir = beside(&root, "old-999999");

    std::fs::create_dir_all(root.join("i18n")).unwrap();
    std::fs::create_dir_all(staged.join("i18n")).unwrap();
    std::fs::write(root.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(root.join("app.dll"), b"v1-dll").unwrap();
    std::fs::write(root.join("i18n").join("en.json"), b"v1-en").unwrap();
    std::fs::write(root.join("install.json"), br#"{"app":"pin"}"#).unwrap();

    std::fs::write(staged.join("app.exe"), b"v2-exe-longer").unwrap();
    std::fs::write(staged.join("app.dll"), b"v2-dll-longer").unwrap();
    std::fs::write(staged.join("i18n").join("en.json"), b"v2-en-longer").unwrap();

    // Hold real Win32 directory handles (no FILE_SHARE_DELETE) on BOTH root and root\i18n.
    let _pin_root = pin_dir_handle(&root);
    let _pin_i18n = pin_dir_handle(&root.join("i18n"));
    assert!(is_dir_hold_error(
        &std::fs::rename(&root, &old_dir).unwrap_err()
    ));

    // 1. Mid-populate Fail -> LIFO rollback restores BOTH staged and root 100% intact.
    let fail_plan = FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_WIN_INPLACE_MID_POPULATE.to_owned()),
        FaultAction::Fail("simulated mid-populate failure".to_owned()),
    );
    let (err, status) = with_fault_plan(fail_plan, || {
        publish_inplace(&root, &staged, &old_dir, Some("app.exe"), Some("app.dll"))
    })
    .unwrap_err();
    assert_eq!(status, PublishFailure::Restored);
    assert_eq!(err.phase, "populate");
    assert_eq!(std::fs::read(root.join("app.exe")).unwrap(), b"v1-exe");
    assert_eq!(std::fs::read(root.join("app.dll")).unwrap(), b"v1-dll");
    assert_eq!(
        std::fs::read(root.join("i18n").join("en.json")).unwrap(),
        b"v1-en"
    );
    assert_eq!(
        std::fs::read(root.join("install.json")).unwrap(),
        br#"{"app":"pin"}"#
    );
    assert_eq!(
        std::fs::read(staged.join("app.exe")).unwrap(),
        b"v2-exe-longer"
    );
    assert_eq!(
        std::fs::read(staged.join("app.dll")).unwrap(),
        b"v2-dll-longer"
    );
    assert_eq!(
        std::fs::read(staged.join("i18n").join("en.json")).unwrap(),
        b"v2-en-longer"
    );
    assert!(!staged.join("install.json").exists());
    assert!(!old_dir.exists());

    // 2. Mid-populate hard crash -> leaves partial root without app.exe while still pinned;
    //    repair_interrupted restores v1 from dead_old via publish_inplace!
    let crash_plan = FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_WIN_INPLACE_MID_POPULATE.to_owned()),
        FaultAction::Crash(9),
    );
    let (_, crash_status) = with_fault_plan(crash_plan, || {
        publish_inplace(&root, &staged, &old_dir, Some("app.exe"), Some("app.dll"))
    })
    .unwrap_err();
    assert_eq!(crash_status, PublishFailure::Unrestored);
    assert!(root.is_dir() && !root.join("app.exe").is_file());
    assert!(old_dir.join("app.exe").is_file());

    let store = MemoryUpdateStore::default();
    assert!(plain::repair_interrupted(
        &root,
        "app.exe",
        Some("app.dll"),
        Some(&store)
    ));
    assert_eq!(std::fs::read(root.join("app.exe")).unwrap(), b"v1-exe");
    assert_eq!(std::fs::read(root.join("app.dll")).unwrap(), b"v1-dll");
    assert_eq!(
        std::fs::read(root.join("i18n").join("en.json")).unwrap(),
        b"v1-en"
    );
    assert!(!old_dir.exists());

    // 3. Hard-kill leaving empty pinned root with verified stage receipt -> promotes verified stage.
    let staged_v3 = beside(&root, &format!("ready-{}-1-2", "b".repeat(64)));
    std::fs::create_dir_all(&staged_v3).unwrap();
    std::fs::write(staged_v3.join("app.exe"), b"v3-promoted").unwrap();
    std::fs::write(staged_v3.join("app.dll"), b"v3-dll").unwrap();
    receipt::stage(
        &root,
        &staged_v3,
        "app.exe",
        Some("app.dll"),
        "3.0.0",
        &"b".repeat(64),
        &store,
    )
    .expect("write verified stage receipt");
    std::fs::remove_file(root.join("app.exe")).unwrap();
    assert!(plain::repair_interrupted(
        &root,
        "app.exe",
        Some("app.dll"),
        Some(&store)
    ));
    assert_eq!(
        std::fs::read(root.join("app.exe")).unwrap(),
        b"v3-promoted"
    );
    assert_eq!(std::fs::read(root.join("app.dll")).unwrap(), b"v3-dll");

    // 4. Reparse point inside staged fails closed with PublishFailure::Unchanged.
    let victim = sandbox.join("victim");
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("keep.txt"), b"safe").unwrap();
    let bad_stage = beside(&root, "ready-junc");
    std::fs::create_dir_all(&bad_stage).unwrap();
    std::fs::write(bad_stage.join("app.exe"), b"v4").unwrap();
    let junc = bad_stage.join("link-out");
    let mklink = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junc)
        .arg(&victim)
        .output()
        .expect("mklink /J");
    assert!(mklink.status.success());
    let (junc_err, junc_status) = publish_inplace(
        &root,
        &bad_stage,
        &beside(&root, "old-junc"),
        Some("app.exe"),
        None,
    )
    .unwrap_err();
    assert_eq!(junc_status, PublishFailure::Unchanged);
    assert!(junc_err.io.to_string().contains("reparse"));
    assert_eq!(
        std::fs::read(root.join("app.exe")).unwrap(),
        b"v3-promoted"
    );
    let _ = std::process::Command::new("cmd")
        .args(["/C", "rmdir"])
        .arg(&junc)
        .status();

    drop(_pin_i18n);
    drop(_pin_root);
    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn txf_zero_repeat_probe_ledger_and_non_poisoning() {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use crate::fault::FaultLedger;
    use crate::tx::windows::{
        FAULT_WIN_TXF_UNSUPPORTED, SwapMode, os_has_txf_driver, retire_dir_retrying,
    };
    use crate::windows::beside;
    use crate::windows::supervisor::publish_with_retry_for;

    let sandbox = temp_sandbox("txf-latch");
    let root = sandbox.join("LatchApp");
    let staged = beside(&root, "ready-v2");
    let old = beside(&root, "old-1");
    let updates = sandbox.join("updates");
    for d in [&root, &staged, &updates] {
        std::fs::create_dir_all(d).unwrap();
    }
    let held_file = root.join("held.bin");
    std::fs::write(&held_file, b"v1").unwrap();
    std::fs::write(staged.join("held.bin"), b"v2").unwrap();

    // Hold held.bin with share_mode(0) for 90ms so publish_with_retry_for executes multiple tries.
    let locked = Arc::new(AtomicBool::new(false));
    let (l2, p2) = (locked.clone(), held_file.clone());
    let holder = std::thread::spawn(move || {
        let _g = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&p2)
            .unwrap();
        l2.store(true, Ordering::Release);
        std::thread::sleep(Duration::from_millis(90));
    });
    while !locked.load(Ordering::Acquire) {
        std::thread::yield_now();
    }

    let ledger_path = updates.join("txf-probe-ledger.jsonl");
    let plan = FaultPlan::default().with_ledger(&ledger_path).with_rule(
        FaultSite::Custom(FAULT_WIN_TXF_UNSUPPORTED.to_owned()),
        FaultAction::Fail("enlist".to_owned()),
    );
    let log = ApplyLog::new(&updates);
    let mode = with_fault_plan(plan, || {
        publish_with_retry_for(&root, &staged, &old, Some("held.bin"), None, &log)
    })
    .expect("plain fallback must succeed after transient hold");
    holder.join().unwrap();
    assert_eq!(mode, SwapMode::Plain);
    assert_eq!(std::fs::read(root.join("held.bin")).unwrap(), b"v2");

    // KTM must have been probed AT MOST ONCE across all retry attempts.
    let probes = FaultLedger::new(&ledger_path).read_all().unwrap();
    assert_eq!(
        probes.len(),
        1,
        "expected exactly 1 KTM probe before latching off, got: {probes:?}"
    );

    // retire_dir_retrying must also probe KTM at most once and latch off cleanly.
    let retire_ledger = updates.join("txf-retire-ledger.jsonl");
    let retire_plan = FaultPlan::default().with_ledger(&retire_ledger).with_rule(
        FaultSite::Custom(FAULT_WIN_TXF_UNSUPPORTED.to_owned()),
        FaultAction::Fail("create".to_owned()),
    );
    let retire_mode = with_fault_plan(retire_plan, || retire_dir_retrying(&old, None))
        .expect("retire_dir_retrying fallback");
    assert_eq!(retire_mode, SwapMode::Plain);
    assert_eq!(FaultLedger::new(&retire_ledger).read_all().unwrap().len(), 1);

    // Process-global state MUST NOT be poisoned after exiting with_fault_plan.
    let staged_v3 = beside(&root, "ready-v3");
    let old_v3 = beside(&root, "old-3");
    std::fs::create_dir_all(&staged_v3).unwrap();
    std::fs::write(staged_v3.join("held.bin"), b"v3").unwrap();
    let mode_after = publish_with_retry_for(&root, &staged_v3, &old_v3, Some("held.bin"), None, &log)
        .expect("subsequent publish without fault plan");
    if os_has_txf_driver() {
        assert_eq!(mode_after, SwapMode::Transacted);
    } else {
        assert_eq!(mode_after, SwapMode::Plain);
    }

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn publish_error_diag_format_sanitizes_http_words_and_avoids_double_version_prefix() {
    use crate::tx::windows::format_publish_error;
    use crate::windows::receipt;

    let sandbox = temp_sandbox("diag-format");
    let root = sandbox.join("DiagApp");
    let updates = sandbox.join("updates");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("app.exe"), b"exe").unwrap();

    let diag = format_publish_error(
        "evacuate",
        &root.join("app.exe"),
        &root,
        "app.exe",
        None,
        &io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION as i32),
    );
    assert!(diag.starts_with("evacuate 'app.exe' blocked: "), "diag: {diag}");
    assert!(
        diag.contains("[Win32 32: ERROR_SHARING_VIOLATION]"),
        "diag: {diag}"
    );
    assert!(
        diag.contains(r"directory handle held by external watcher/antivirus; see Updates\apply.log"),
        "diag: {diag}"
    );
    let lower = diag.to_ascii_lowercase();
    assert!(!lower.contains("refused"), "diag: {diag}");
    assert!(!lower.contains("timeout"), "diag: {diag}");
    assert!(!lower.contains("timed out"), "diag: {diag}");

    // Ensure forbidden words inside OS messages AND failing paths/leaves are scrubbed cleanly.
    let nasty_path = root.join("timeout-refused-timed out.dll");
    let scrubbed = format_publish_error(
        "move",
        &nasty_path,
        &root,
        "app.exe",
        None,
        &io::Error::other("connection refused; operation timed out after timeout"),
    );
    let scrub_lower = scrubbed.to_ascii_lowercase();
    assert!(!scrub_lower.contains("refused"), "scrubbed: {scrubbed}");
    assert!(!scrub_lower.contains("timeout"), "scrubbed: {scrubbed}");
    assert!(!scrub_lower.contains("timed out"), "scrubbed: {scrubbed}");

    // Storing `diag` directly into apply-error.json must never duplicate the version string.
    receipt::record_apply_failure(&updates, "2.5.0", &diag);
    let toast = receipt::take_apply_failure(&updates, "1.0.0", None).expect("toast message");
    assert_eq!(
        toast.matches("2.5.0").count(),
        1,
        "toast must not repeat version prefix: {toast}"
    );
    assert!(toast.contains("[Win32 32: ERROR_SHARING_VIOLATION]"));

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn stage_with_channel_retires_displaced_self_pid_ready_dir() {
    use crate::store::MemoryUpdateStore;
    use crate::windows::{beside, receipt};

    let sandbox = temp_sandbox("displaced-stage");
    let root = sandbox.join("StageApp");
    std::fs::create_dir_all(&root).unwrap();
    let pid = std::process::id();
    let sha1 = "1".repeat(64);
    let sha2 = "2".repeat(64);
    let d1 = beside(&root, &format!("ready-{sha1}-{pid}-1"));
    let d2 = beside(&root, &format!("ready-{sha2}-{pid}-2"));
    for (d, bytes) in [(&d1, b"v2-exe".as_slice()), (&d2, b"v3-exe".as_slice())] {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(d.join("app.exe"), bytes).unwrap();
    }

    let store = MemoryUpdateStore::default();
    receipt::stage_with_channel(&root, &d1, "app.exe", None, "2.0.0", &sha1, Some("dev"), &store)
        .expect("stage v2");
    assert!(d1.is_dir());

    receipt::stage_with_channel(&root, &d2, "app.exe", None, "3.0.0", &sha2, Some("dev"), &store)
        .expect("stage v3");
    assert!(!d1.exists(), "displaced self-PID ready dir must be retired");
    assert!(d2.is_dir(), "active staged ready dir must remain");

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn repair_interrupted_phase1_phase2_and_merge_zero_asset_loss() {
    use crate::store::MemoryUpdateStore;
    use crate::tx::windows::{
        EVACUATION_COMPLETE_MARKER, FAULT_WIN_INPLACE_MID_POPULATE, publish_inplace,
    };
    use crate::windows::{beside, plain, receipt};

    let sandbox = temp_sandbox("inplace-asset-repair");

    // 1. Phase-2 mid-populate crash (`EVACUATION_COMPLETE_MARKER` present in dead_old):
    //    `i18n/en.txt`, `v2-extra.dat`, and `app.dll` already moved into root1 while `app.exe`
    //    stayed in staged1. Repair must clean partial v2 leftovers, restore 100% of v1, omit the
    //    marker from root1, clear the broken staged receipt, and retire staged1.
    let root1 = sandbox.join("AppPhase2");
    let sha1 = "e".repeat(64);
    let staged1 = beside(&root1, &format!("ready-{sha1}-{}-1", std::process::id()));
    let old1 = beside(&root1, "old-999998");
    std::fs::create_dir_all(root1.join("i18n")).unwrap();
    std::fs::create_dir_all(staged1.join("i18n")).unwrap();
    std::fs::write(root1.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(root1.join("app.dll"), b"v1-dll").unwrap();
    std::fs::write(root1.join("i18n").join("en.txt"), b"v1-en").unwrap();
    std::fs::write(staged1.join("app.exe"), b"v2-exe-new").unwrap();
    std::fs::write(staged1.join("app.dll"), b"v2-dll-new").unwrap();
    std::fs::write(staged1.join("v2-extra.dat"), b"v2-leftover").unwrap();
    std::fs::write(staged1.join("i18n").join("en.txt"), b"v2-en-new").unwrap();

    let store1 = MemoryUpdateStore::default();
    receipt::stage(
        &root1,
        &staged1,
        "app.exe",
        Some("app.dll"),
        "2.0.0",
        &sha1,
        &store1,
    )
    .expect("stage receipt v2");

    let pin1 = pin_dir_handle(&root1);
    let crash_plan = FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_WIN_INPLACE_MID_POPULATE.to_owned()),
        FaultAction::Crash(9),
    );
    let (_, st) = with_fault_plan(crash_plan, || {
        publish_inplace(&root1, &staged1, &old1, Some("app.exe"), Some("app.dll"))
    })
    .unwrap_err();
    assert_eq!(st, PublishFailure::Unrestored);
    assert!(old1.join(EVACUATION_COMPLETE_MARKER).is_file());
    assert!(root1.join("i18n").join("en.txt").is_file() && root1.join("app.dll").is_file());
    assert!(root1.join("v2-extra.dat").is_file() && !staged1.join("app.dll").exists());
    assert!(staged1.join("app.exe").is_file() && !root1.join("app.exe").is_file());

    assert!(plain::repair_interrupted(
        &root1,
        "app.exe",
        Some("app.dll"),
        Some(&store1)
    ));
    assert_eq!(std::fs::read(root1.join("app.exe")).unwrap(), b"v1-exe");
    assert_eq!(std::fs::read(root1.join("app.dll")).unwrap(), b"v1-dll");
    assert_eq!(
        std::fs::read(root1.join("i18n").join("en.txt")).unwrap(),
        b"v1-en"
    );
    assert!(!root1.join("v2-extra.dat").exists());
    assert!(!root1.join(EVACUATION_COMPLETE_MARKER).exists());
    assert!(receipt::staged(&store1).is_none() && !staged1.exists());
    drop(pin1);

    // 2. Phase-1 interrupted evacuation (NO `EVACUATION_COMPLETE_MARKER` in dead_old):
    //    untouched v1 `assets.dat` still sits in pinned root_p1 while `app.exe` moved to old_p1.
    //    Repair MUST non-destructively merge old_p1 back into root_p1 preserving `assets.dat`!
    let root_p1 = sandbox.join("AppPhase1");
    let old_p1 = beside(&root_p1, "old-999996");
    std::fs::create_dir_all(&root_p1).unwrap();
    std::fs::create_dir_all(&old_p1).unwrap();
    std::fs::write(root_p1.join("assets.dat"), b"v1-untouched-asset").unwrap();
    std::fs::write(old_p1.join("app.exe"), b"v1-evacuated-exe").unwrap();
    let pin_p1 = pin_dir_handle(&root_p1);
    let store_p1 = MemoryUpdateStore::default();
    assert!(plain::repair_interrupted(
        &root_p1,
        "app.exe",
        None,
        Some(&store_p1)
    ));
    assert_eq!(
        std::fs::read(root_p1.join("app.exe")).unwrap(),
        b"v1-evacuated-exe"
    );
    assert_eq!(
        std::fs::read(root_p1.join("assets.dat")).unwrap(),
        b"v1-untouched-asset"
    );
    assert!(!old_p1.exists());
    drop(pin_p1);

    // 3. Partial root WITHOUT dead_old: merge remaining staged entries preserving already-moved
    //    v2 assets inside root.
    let root2 = sandbox.join("AppMergeOnly");
    let sha2 = "f".repeat(64);
    let staged2 = beside(&root2, &format!("ready-{sha2}-{}-2", std::process::id()));
    std::fs::create_dir_all(root2.join("i18n")).unwrap();
    std::fs::create_dir_all(&staged2).unwrap();
    std::fs::write(root2.join("i18n").join("en.txt"), b"v2-already-moved").unwrap();
    std::fs::write(staged2.join("app.exe"), b"v2-exe-only").unwrap();
    std::fs::write(staged2.join("app.dll"), b"v2-dll-only").unwrap();
    let store2 = MemoryUpdateStore::default();
    receipt::stage(
        &root2,
        &staged2,
        "app.exe",
        Some("app.dll"),
        "2.0.0",
        &sha2,
        &store2,
    )
    .expect("stage receipt merge");
    let pin2 = pin_dir_handle(&root2);
    assert!(plain::repair_interrupted(
        &root2,
        "app.exe",
        Some("app.dll"),
        Some(&store2)
    ));
    assert_eq!(
        std::fs::read(root2.join("app.exe")).unwrap(),
        b"v2-exe-only"
    );
    assert_eq!(
        std::fs::read(root2.join("i18n").join("en.txt")).unwrap(),
        b"v2-already-moved"
    );
    drop(pin2);

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn txf_place_new_and_commit_errors_never_trigger_inplace() {
    use crate::tx::windows::{FAULT_WIN_TXF_PHASE_FAIL, os_has_txf_driver};
    use crate::windows::{beside, plain};

    if !os_has_txf_driver() {
        return;
    }
    let sandbox = temp_sandbox("txf-phase-no-inplace");
    let root = sandbox.join("TxfPhaseApp");
    let staged = beside(&root, "ready-v2");
    let prev = beside(&root, "old-1");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(root.join("app.exe"), b"v1-live").unwrap();
    std::fs::write(staged.join("app.exe"), b"v2-staged").unwrap();

    for (phase_fault, expected_phase) in [("place", "place"), ("commit", "commit")] {
        let plan = FaultPlan::default().with_rule(
            FaultSite::Custom(FAULT_WIN_TXF_PHASE_FAIL.to_owned()),
            FaultAction::Fail(phase_fault.to_owned()),
        );
        let mut try_txf = true;
        let (err, status) = with_fault_plan(plan, || {
            plain::publish_ext(
                &root,
                &staged,
                &prev,
                Some("app.exe"),
                None,
                &mut try_txf,
                true,
            )
        })
        .unwrap_err();
        assert_eq!(status, PublishFailure::Unchanged);
        assert_eq!(err.phase, expected_phase);
        assert_eq!(err.io.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
        assert!(try_txf, "real TxF phase error must not latch off TxF");
        assert_eq!(std::fs::read(root.join("app.exe")).unwrap(), b"v1-live");
        assert_eq!(std::fs::read(staged.join("app.exe")).unwrap(), b"v2-staged");
        assert!(!prev.exists());
    }

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn inplace_incomplete_rollback_aborts_before_restoring_exe() {
    use crate::tx::windows::{FAULT_WIN_INPLACE_MID_POPULATE, publish_inplace};
    use crate::windows::beside;

    let sandbox = temp_sandbox("inplace-incomplete-rb");
    let root = sandbox.join("HalfRbApp");
    let staged = beside(&root, "ready-v2");
    let old_dir = beside(&root, "old-999997");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(root.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(root.join("asset.bin"), b"v1-asset").unwrap();
    std::fs::write(staged.join("app.exe"), b"v2-exe").unwrap();
    std::fs::write(staged.join("asset.bin"), b"v2-asset").unwrap();

    let pin = pin_dir_handle(&root);
    let plan = FaultPlan::default()
        .with_rule(
            FaultSite::Custom(FAULT_WIN_INPLACE_MID_POPULATE.to_owned()),
            FaultAction::Fail("populate blocked".to_owned()),
        )
        .with_rule(
            FaultSite::RollbackFail,
            FaultAction::Fail("sibling restore blocked".to_owned()),
        );
    let (err, status) = with_fault_plan(plan, || {
        publish_inplace(&root, &staged, &old_dir, Some("app.exe"), None)
    })
    .unwrap_err();
    assert_eq!(status, PublishFailure::Unrestored);
    assert!(err.io.to_string().contains("sibling restore blocked"));
    assert!(
        !root.join("app.exe").is_file(),
        "incomplete rollback must NOT restore exe into a broken root"
    );
    assert!(
        old_dir.join("app.exe").is_file(),
        "exe must remain in old_dir for subsequent crash recovery"
    );

    drop(pin);
    std::fs::remove_dir_all(&sandbox).ok();
}