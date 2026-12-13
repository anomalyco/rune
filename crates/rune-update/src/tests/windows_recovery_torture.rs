//! Windows plain-swap rollback retry, rollback diagnostic preservation, and supervisor
//! post-publish identity mismatch recovery tests.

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
use crate::tx::windows::{
    FAULT_SWAP_THREE_STEP_PLACE_NEW, RESTORE_TRIES, is_transient_restore_err,
    publish_plain_with_status, retry_transient,
};
use crate::windows::receipt::ApplyLog;
use crate::windows::supervisor::recover_post_publish_mismatch;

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
fn supervisor_post_publish_mismatch_rolls_back_and_decides_relaunch() {
    let sandbox = temp_sandbox("post-publish-mismatch");
    let updates = sandbox.join("updates");
    let log = ApplyLog::new(&updates);

    // 1. Rollback restores prior install when old_dir exists; relaunch=true marks Restored + relaunch.
    let root1 = sandbox.join("app1");
    let old1 = sandbox.join(".app1.old-1");
    let staged1 = sandbox.join(".app1.ready-v2");
    std::fs::create_dir_all(&root1).unwrap();
    std::fs::create_dir_all(&old1).unwrap();
    std::fs::write(root1.join("app.exe"), b"v2-mismatched").unwrap();
    std::fs::write(old1.join("app.exe"), b"v1-prior").unwrap();
    let args1 = mk_args(root1.clone(), staged1, updates.clone(), true);
    let rec1 = recover_post_publish_mismatch(&args1, &old1, None, &log);
    assert_eq!(rec1.status, PublishFailure::Restored);
    assert_eq!(rec1.kind, ApplyFailureKind::VerificationFailed);
    assert!(rec1.relaunch_runnable);
    assert_eq!(std::fs::read(root1.join("app.exe")).unwrap(), b"v1-prior");
    assert!(!old1.exists());

    // 2. When old_dir is gone but a runnable root exe exists (e.g. concurrent updater),
    //    status is Unrestored yet relaunch_runnable stays true so Restart does not vanish.
    let root2 = sandbox.join("app2");
    let old2 = sandbox.join(".app2.old-2");
    let staged2 = sandbox.join(".app2.ready-v2");
    std::fs::create_dir_all(&root2).unwrap();
    std::fs::write(root2.join("app.exe"), b"v3-concurrent").unwrap();
    let args2 = mk_args(root2.clone(), staged2, updates.clone(), true);
    let rec2 = recover_post_publish_mismatch(&args2, &old2, None, &log);
    assert_eq!(rec2.status, PublishFailure::Unrestored);
    assert_eq!(rec2.kind, ApplyFailureKind::RollbackFailed);
    assert!(rec2.relaunch_runnable);
    assert_eq!(
        std::fs::read(root2.join("app.exe")).unwrap(),
        b"v3-concurrent"
    );

    // 3. When neither old_dir nor root exe exists, status is Unrestored and relaunch is suppressed.
    let root3 = sandbox.join("app3");
    let old3 = sandbox.join(".app3.old-3");
    let staged3 = sandbox.join(".app3.ready-v2");
    let args3 = mk_args(root3, staged3, updates.clone(), true);
    let rec3 = recover_post_publish_mismatch(&args3, &old3, None, &log);
    assert_eq!(rec3.status, PublishFailure::Unrestored);
    assert_eq!(rec3.kind, ApplyFailureKind::RollbackFailed);
    assert!(!rec3.relaunch_runnable);

    // 4. Quit-only (relaunch=false) restores prior install without requesting relaunch.
    let root4 = sandbox.join("app4");
    let old4 = sandbox.join(".app4.old-4");
    let staged4 = sandbox.join(".app4.ready-v2");
    std::fs::create_dir_all(&root4).unwrap();
    std::fs::create_dir_all(&old4).unwrap();
    std::fs::write(root4.join("app.exe"), b"v2-mismatched").unwrap();
    std::fs::write(old4.join("app.exe"), b"v1-prior").unwrap();
    let args4 = mk_args(root4.clone(), staged4, updates.clone(), false);
    let rec4 = recover_post_publish_mismatch(&args4, &old4, None, &log);
    assert_eq!(rec4.status, PublishFailure::Restored);
    assert_eq!(rec4.kind, ApplyFailureKind::VerificationFailed);
    assert!(!rec4.relaunch_runnable);
    assert_eq!(std::fs::read(root4.join("app.exe")).unwrap(), b"v1-prior");

    let apply_log = std::fs::read_to_string(updates.join("apply.log")).unwrap();
    assert!(apply_log.contains("rollback restored previous install after identity mismatch"));
    assert!(apply_log.contains("runnable install remains at root; relaunching"));

    std::fs::remove_dir_all(&sandbox).ok();
}
