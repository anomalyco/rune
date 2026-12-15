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
