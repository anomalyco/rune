//! Windows O(1) `BundleStamp` / `SwapId` supervisor identity, fail-closed `verify_staged_authenticode`
//! gating, and KTM TxF availability tests.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crate::apply::WindowsApplyArgs;
use crate::crypto::{DigestHasher, DigestProvider, ShaDigestProvider};
use crate::fault::{FaultAction, FaultPlan, FaultSite, with_fault_plan};
use crate::handoff::windows::PublishFailure;
use crate::model::UpdateError;
use crate::store::ApplyFailureKind;
use crate::tx::windows::{FAULT_WIN_TXF_UNSUPPORTED, os_has_txf_driver};
use crate::windows::bundle::FAULT_WIN_DISABLE_FILE_ID_INFO;
use crate::windows::receipt::{ApplyLog, peek_apply_failure_info};
use crate::windows::recovery::recover_post_publish_mismatch_with;
use crate::windows::stamp::{BundleStamp, SwapId, identify_for_swap_with, stamp_bundle};
use crate::windows::supervisor::{
    FAULT_WIN_PUBLISH_SHARING_VIOLATION, QUICK_TRIES, SupervisorConfig,
    publish_with_retry_for_inner, run_apply_args_with_digest,
};
use crate::windows::{beside, verify_staged_authenticode};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_sandbox(tag: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rune-update-win-fast-id-{tag}-{}-{seq}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("create sandbox dir");
    dir
}

struct CountingDigest(AtomicUsize);

impl CountingDigest {
    fn new() -> Self {
        Self(AtomicUsize::new(0))
    }

    fn calls(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }

    fn reset(&self) {
        self.0.store(0, Ordering::Release);
    }
}

impl DigestProvider for CountingDigest {
    fn sha256(&self) -> Result<Box<dyn DigestHasher>, UpdateError> {
        self.0.fetch_add(1, Ordering::AcqRel);
        ShaDigestProvider.sha256()
    }

    fn sha512(&self) -> Result<Box<dyn DigestHasher>, UpdateError> {
        self.0.fetch_add(1, Ordering::AcqRel);
        ShaDigestProvider.sha512()
    }
}

fn no_file_id_plan() -> FaultPlan {
    FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_WIN_DISABLE_FILE_ID_INFO.to_owned()),
        FaultAction::Fail("no file_id".to_owned()),
    )
}

#[test]
fn swap_id_matches_across_parent_rename_without_hashing_and_fails_closed() {
    let sandbox = temp_sandbox("swap-id");
    let staged = sandbox.join("staged");
    let root = sandbox.join("root");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(staged.join("app.exe"), b"exe-v2-bytes").unwrap();
    std::fs::write(staged.join("app.dll"), b"dll-v2-bytes").unwrap();

    let counter = CountingDigest::new();
    let id = identify_for_swap_with(&staged, "app.exe", Some("app.dll"), &counter)
        .expect("identify staged bundle");
    assert!(id.is_stamp(), "NTFS must produce an O(1) stamp");
    assert_eq!(counter.calls(), 0, "O(1) stamp must not hash binaries");

    // Parent-directory rename updates the directory's own ChangeTime while leaving child files'
    // FileIdInfo, length, LastWriteTime, and ChangeTime intact.
    std::thread::sleep(Duration::from_millis(25));
    std::fs::rename(&staged, &root).unwrap();
    assert!(id.matches(&root, "app.exe", Some("app.dll"), &counter));
    assert_eq!(counter.calls(), 0);

    // Same-length in-place overwrite changes LastWriteTime and ChangeTime -> must fail closed.
    std::thread::sleep(Duration::from_millis(25));
    std::fs::write(root.join("app.dll"), b"dll-TAMPERED").unwrap();
    assert!(!id.matches(&root, "app.exe", Some("app.dll"), &counter));

    // Length change -> must fail closed.
    let id2 = identify_for_swap_with(&root, "app.exe", Some("app.dll"), &counter).unwrap();
    std::fs::write(root.join("app.dll"), b"dll-longer-payload").unwrap();
    assert!(!id2.matches(&root, "app.exe", Some("app.dll"), &counter));

    // Field-level mismatches (len, last_write_time, change_time, dll presence, dir id).
    let base = stamp_bundle(&root, "app.exe", Some("app.dll")).expect("live stamp");
    let mut bad_lwt = base;
    bad_lwt.exe.last_write_time += 1;
    let mut bad_ct = base;
    bad_ct.exe.change_time += 1;
    let mut bad_len = base;
    bad_len.exe.len += 1;
    let mut bad_dll_ct = base;
    bad_dll_ct.dll.as_mut().unwrap().change_time += 1;
    let bad_missing_dll = BundleStamp { dll: None, ..base };
    let mut bad_dir = base;
    bad_dir.dir.identifier[0] ^= 0xFF;
    for bad in [
        bad_lwt,
        bad_ct,
        bad_len,
        bad_dll_ct,
        bad_missing_dll,
        bad_dir,
    ] {
        assert!(!SwapId::Stamp(bad).matches(&root, "app.exe", Some("app.dll"), &counter));
    }

    // Disabling FileIdInfo while matching an existing stamp fails closed.
    assert!(!with_fault_plan(no_file_id_plan(), || {
        SwapId::Stamp(base).matches(&root, "app.exe", Some("app.dll"), &counter)
    }));

    // Recreating app.dll with identical bytes changes FileIdInfo/timestamps -> fails closed.
    std::thread::sleep(Duration::from_millis(25));
    std::fs::remove_file(root.join("app.dll")).unwrap();
    std::fs::write(root.join("app.dll"), b"dll-longer-payload").unwrap();
    assert!(!SwapId::Stamp(base).matches(&root, "app.exe", Some("app.dll"), &counter));

    // Single-exe bundle (no companion DLL) also works in O(1).
    std::fs::remove_file(root.join("app.dll")).unwrap();
    counter.reset();
    let single = identify_for_swap_with(&root, "app.exe", Some("app.dll"), &counter).unwrap();
    assert!(single.is_stamp());
    assert_eq!(counter.calls(), 0);
    assert!(single.matches(&root, "app.exe", Some("app.dll"), &counter));
    // Dropping a new companion DLL must fail closed against a single-exe stamp.
    std::fs::write(root.join("app.dll"), b"surprise-dll").unwrap();
    assert!(!single.matches(&root, "app.exe", Some("app.dll"), &counter));

    // FAT32 / exFAT simulation falls back to full SHA-256 identification and matching.
    counter.reset();
    let full = with_fault_plan(no_file_id_plan(), || {
        identify_for_swap_with(&root, "app.exe", Some("app.dll"), &counter).unwrap()
    });
    assert!(!full.is_stamp());
    assert_eq!(counter.calls(), 2);
    assert!(with_fault_plan(no_file_id_plan(), || {
        full.matches(&root, "app.exe", Some("app.dll"), &counter)
    }));
    std::fs::write(root.join("app.dll"), b"surprise-BAD").unwrap();
    assert!(!with_fault_plan(no_file_id_plan(), || {
        full.matches(&root, "app.exe", Some("app.dll"), &counter)
    }));

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn verify_staged_authenticode_skips_full_verify_only_when_stamp_and_embedded_match() {
    let sandbox = temp_sandbox("auth-gate");
    std::fs::write(sandbox.join("app.exe"), b"exe-bytes").unwrap();
    std::fs::write(sandbox.join("app.dll"), b"dll-bytes").unwrap();
    let stamp = stamp_bundle(&sandbox, "app.exe", Some("app.dll")).expect("stamp");

    // 1. Matching stamp + embedded signer passes on both binaries -> full verify skipped.
    let (mut emb, mut full) = (0usize, 0usize);
    verify_staged_authenticode(
        &sandbox,
        "app.exe",
        Some("app.dll"),
        Some(&stamp),
        |_| {
            emb += 1;
            true
        },
        |_| {
            full += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!((emb, full), (2, 0));

    // 2. Embedded signer rejection on companion DLL falls back to full verify of both binaries.
    let (mut emb, mut full) = (0usize, 0usize);
    verify_staged_authenticode(
        &sandbox,
        "app.exe",
        Some("app.dll"),
        Some(&stamp),
        |_| {
            emb += 1;
            emb == 1
        },
        |_| {
            full += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!((emb, full), (2, 2));

    // 3. Missing stamp (unverified/adopted), disabled FileIdInfo, and altered stamp fields all
    //    fall back to full verify without accepting the fast path.
    let mut altered_ct = stamp;
    altered_ct.dll.as_mut().unwrap().change_time += 1;
    let mut altered_lwt = stamp;
    altered_lwt.exe.last_write_time += 1;
    let no_dll_stamp = BundleStamp { dll: None, ..stamp };
    for (case_stamp, dll_arg, want_full) in [
        (None, Some("app.dll"), 2usize),
        (Some(&altered_ct), Some("app.dll"), 2),
        (Some(&altered_lwt), Some("app.dll"), 2),
        (Some(&no_dll_stamp), Some("app.dll"), 2),
        (Some(&stamp), None, 1),
    ] {
        let (mut emb, mut full) = (0usize, 0usize);
        verify_staged_authenticode(
            &sandbox,
            "app.exe",
            dll_arg,
            case_stamp,
            |_| {
                emb += 1;
                true
            },
            |_| {
                full += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!((emb, full), (0, want_full));
    }

    let (mut emb, mut full) = (0usize, 0usize);
    with_fault_plan(no_file_id_plan(), || {
        verify_staged_authenticode(
            &sandbox,
            "app.exe",
            Some("app.dll"),
            Some(&stamp),
            |_| {
                emb += 1;
                true
            },
            |_| {
                full += 1;
                Ok(())
            },
        )
    })
    .unwrap();
    assert_eq!((emb, full), (0, 2));

    // 4. Same-length in-place file edit forces full verify and propagates its error.
    std::thread::sleep(Duration::from_millis(25));
    std::fs::write(sandbox.join("app.dll"), b"dll-EDITS").unwrap();
    let (mut emb, mut full) = (0usize, 0usize);
    let err = verify_staged_authenticode(
        &sandbox,
        "app.exe",
        Some("app.dll"),
        Some(&stamp),
        |_| {
            emb += 1;
            true
        },
        |_| {
            full += 1;
            Err("rejected by WinVerifyTrust".to_owned())
        },
    )
    .unwrap_err();
    assert_eq!((emb, full), (0, 1));
    assert!(err.contains("WinVerifyTrust"));

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn supervisor_quit_only_swap_and_stamp_mismatch_recovery_avoid_hashing() {
    let sandbox = temp_sandbox("sup-zero-hash");
    let root = sandbox.join("App");
    let updates = sandbox.join("updates");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::write(root.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(root.join("app.dll"), b"v1-dll").unwrap();

    let staged_v2 = beside(&root, "ready-v2");
    std::fs::create_dir_all(&staged_v2).unwrap();
    std::fs::write(staged_v2.join("app.exe"), b"v2-exe").unwrap();
    std::fs::write(staged_v2.join("app.dll"), b"v2-dll-payload").unwrap();

    let cfg = SupervisorConfig {
        companion_dll: Some("app.dll".to_owned()),
        on_post_publish_refresh: Some(Arc::new(|_| Ok(false))),
        ..Default::default()
    };
    let args_v2 = WindowsApplyArgs {
        wait: 0,
        cwd: sandbox.clone(),
        root: root.clone(),
        staged: staged_v2,
        exe: "app.exe".to_owned(),
        version: "2.0.0".to_owned(),
        sha256: "2".repeat(64),
        updates: updates.clone(),
        relaunch: false,
        rest: Vec::new(),
    };
    let counter = CountingDigest::new();
    assert_eq!(run_apply_args_with_digest(&args_v2, &cfg, &counter), 0);
    assert_eq!(
        counter.calls(),
        0,
        "transacted NTFS swap must hash neither staged nor prior bundle"
    );
    assert_eq!(
        std::fs::read(root.join("app.dll")).unwrap(),
        b"v2-dll-payload"
    );

    // Plain fallback under FAULT_WIN_TXF_UNSUPPORTED also hashes zero bytes.
    let staged_v3 = beside(&root, "ready-v3");
    std::fs::create_dir_all(&staged_v3).unwrap();
    std::fs::write(staged_v3.join("app.exe"), b"v3-exe").unwrap();
    std::fs::write(staged_v3.join("app.dll"), b"v3-dll-payload").unwrap();
    let args_v3 = WindowsApplyArgs {
        staged: staged_v3,
        version: "3.0.0".to_owned(),
        sha256: "3".repeat(64),
        ..args_v2.clone()
    };
    let plain_plan = FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_WIN_TXF_UNSUPPORTED.to_owned()),
        FaultAction::Fail("enlist".to_owned()),
    );
    assert_eq!(
        with_fault_plan(plain_plan, || {
            run_apply_args_with_digest(&args_v3, &cfg, &counter)
        }),
        0
    );
    assert_eq!(counter.calls(), 0);
    let apply_log = std::fs::read_to_string(updates.join("apply.log")).unwrap();
    assert!(apply_log.contains("staged build identified"), "{apply_log}");
    assert!(
        apply_log.contains("2.0.0 is in place (transacted)"),
        "{apply_log}"
    );
    assert!(
        apply_log.contains("3.0.0 is in place (plain-fallback)"),
        "{apply_log}"
    );

    // Stamp-based post-publish mismatch recovery restores intact prior bundle without hashing.
    let old_ok = beside(&root, "old-ok");
    std::fs::create_dir_all(&old_ok).unwrap();
    std::fs::write(old_ok.join("app.exe"), b"prior-exe").unwrap();
    std::fs::write(old_ok.join("app.dll"), b"prior-dll").unwrap();
    let prior_stamp =
        identify_for_swap_with(&old_ok, "app.exe", Some("app.dll"), &counter).unwrap();
    let log = ApplyLog::new(&updates);
    let rec_ok = recover_post_publish_mismatch_with(
        &args_v3,
        &old_ok,
        Some("app.dll"),
        Some(&prior_stamp),
        None,
        &counter,
        &log,
    );
    assert_eq!(rec_ok.status, PublishFailure::Restored);
    assert_eq!(rec_ok.kind, ApplyFailureKind::VerificationFailed);
    assert_eq!(counter.calls(), 0);

    // Tampering with the backup in place fails prior stamp verification closed.
    let old_bad = beside(&root, "old-bad");
    std::fs::create_dir_all(&old_bad).unwrap();
    std::fs::write(old_bad.join("app.exe"), b"prior-exe").unwrap();
    let bad_prior_stamp = identify_for_swap_with(&old_bad, "app.exe", None, &counter).unwrap();
    std::thread::sleep(Duration::from_millis(25));
    std::fs::write(old_bad.join("app.exe"), b"prior-BAD").unwrap();
    let args_relaunch = WindowsApplyArgs {
        relaunch: true,
        ..args_v3
    };
    let rec_bad = recover_post_publish_mismatch_with(
        &args_relaunch,
        &old_bad,
        None,
        Some(&bad_prior_stamp),
        None,
        &counter,
        &log,
    );
    assert_eq!(rec_bad.status, PublishFailure::Unrestored);
    assert!(!rec_bad.relaunch_verified);

    std::fs::remove_dir_all(&sandbox).ok();
}

struct MutatingDigest {
    calls: AtomicUsize,
    mutate_on_call: usize,
    target: PathBuf,
    replacement: Vec<u8>,
}

impl MutatingDigest {
    fn new(mutate_on_call: usize, target: PathBuf, replacement: &[u8]) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            mutate_on_call,
            target,
            replacement: replacement.to_vec(),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Acquire)
    }
}

impl DigestProvider for MutatingDigest {
    fn sha256(&self) -> Result<Box<dyn DigestHasher>, UpdateError> {
        let n = self.calls.fetch_add(1, Ordering::AcqRel) + 1;
        if n == self.mutate_on_call {
            std::thread::sleep(Duration::from_millis(25));
            std::fs::write(&self.target, &self.replacement).unwrap();
        }
        ShaDigestProvider.sha256()
    }

    fn sha512(&self) -> Result<Box<dyn DigestHasher>, UpdateError> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        ShaDigestProvider.sha512()
    }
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

fn fast_reach_inplace_plan() -> FaultPlan {
    FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_WIN_PUBLISH_SHARING_VIOLATION.to_owned()),
        FaultAction::RetryThenSucceed {
            attempts: QUICK_TRIES,
        },
    )
}

#[test]
fn inplace_upgrade_hashes_intact_bundle_and_aborts_on_tampered_staged() {
    // 1. Intact pinned root + staged: upgrades both stamps to SHA-256 and finishes via InPlace.
    let sandbox = temp_sandbox("inplace-ok");
    let root = sandbox.join("App");
    let updates = sandbox.join("updates");
    let staged = beside(&root, "ready-v2");
    for d in [&root, &updates, &staged] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(root.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(root.join("app.dll"), b"v1-dll").unwrap();
    std::fs::write(staged.join("app.exe"), b"v2-exe").unwrap();
    std::fs::write(staged.join("app.dll"), b"v2-dll-payload").unwrap();

    let cfg = SupervisorConfig {
        companion_dll: Some("app.dll".to_owned()),
        on_post_publish_refresh: Some(Arc::new(|_| Ok(false))),
        ..Default::default()
    };
    let args = WindowsApplyArgs {
        wait: 0,
        cwd: sandbox.clone(),
        root: root.clone(),
        staged: staged.clone(),
        exe: "app.exe".to_owned(),
        version: "2.0.0".to_owned(),
        sha256: "2".repeat(64),
        updates: updates.clone(),
        relaunch: false,
        rest: Vec::new(),
    };
    let counter = CountingDigest::new();
    let pin = pin_dir_handle(&root);
    let code = with_fault_plan(fast_reach_inplace_plan(), || {
        run_apply_args_with_digest(&args, &cfg, &counter)
    });
    drop(pin);
    assert_eq!(code, 0);
    assert!(
        counter.calls() >= 6,
        "expected staged upgrade (2) + prior upgrade (2) + post-publish match (2), got {}",
        counter.calls()
    );
    assert_eq!(
        std::fs::read(root.join("app.dll")).unwrap(),
        b"v2-dll-payload"
    );
    let log_text = std::fs::read_to_string(updates.join("apply.log")).unwrap();
    assert!(
        log_text.contains("2.0.0 is in place (in-place-fallback)"),
        "{log_text}"
    );
    std::fs::remove_dir_all(&sandbox).ok();

    // 2. Tampered staged BEFORE on_inplace hashes: publish_with_retry_for_inner aborts Unchanged
    //    with zero hash calls and leaves root completely untouched.
    let sandbox = temp_sandbox("inplace-tamper-pre");
    let root = sandbox.join("App");
    let updates = sandbox.join("updates");
    let staged = beside(&root, "ready-v2");
    let old = beside(&root, "old-1");
    for d in [&root, &updates, &staged] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(root.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(staged.join("app.exe"), b"v2-exe").unwrap();
    std::fs::write(staged.join("app.dll"), b"v2-dll-orig").unwrap();

    let counter = CountingDigest::new();
    let expected =
        identify_for_swap_with(&staged, "app.exe", Some("app.dll"), &counter).expect("stamp");
    std::thread::sleep(Duration::from_millis(25));
    std::fs::write(staged.join("app.dll"), b"v2-dll-EVIL").unwrap();

    let log = ApplyLog::new(&updates);
    let pin = pin_dir_handle(&root);
    let (err, status) = with_fault_plan(fast_reach_inplace_plan(), || {
        publish_with_retry_for_inner(
            &root,
            &staged,
            &old,
            Some("app.exe"),
            Some("app.dll"),
            &log,
            &mut || {
                expected
                    .upgrade_to_full(&staged, "app.exe", Some("app.dll"), &counter)
                    .map(|_| ())
            },
        )
    })
    .unwrap_err();
    drop(pin);
    assert_eq!(status, PublishFailure::Unchanged);
    assert_eq!(err.phase, "verify");
    assert_eq!(counter.calls(), 0);
    assert_eq!(std::fs::read(root.join("app.exe")).unwrap(), b"v1-exe");
    assert!(!root.join("app.dll").exists());
    assert!(!old.exists());
    std::fs::remove_dir_all(&sandbox).ok();

    // 3. Mid-hash TOCTOU tampering of staged during on_inplace: post-hash stamp bracket rejects
    //    promotion, aborts before publish_inplace with VerificationFailed, and leaves root intact.
    let sandbox = temp_sandbox("inplace-tamper-mid");
    let root = sandbox.join("App");
    let updates = sandbox.join("updates");
    let staged = beside(&root, "ready-v2");
    for d in [&root, &updates, &staged] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(root.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(root.join("app.dll"), b"v1-dll").unwrap();
    std::fs::write(staged.join("app.exe"), b"v2-exe").unwrap();
    std::fs::write(staged.join("app.dll"), b"v2-dll-orig").unwrap();

    let args = WindowsApplyArgs {
        wait: 0,
        cwd: sandbox.clone(),
        root: root.clone(),
        staged: staged.clone(),
        exe: "app.exe".to_owned(),
        version: "2.0.0".to_owned(),
        sha256: "2".repeat(64),
        updates: updates.clone(),
        relaunch: false,
        rest: Vec::new(),
    };
    let mutating = MutatingDigest::new(1, staged.join("app.dll"), b"v2-dll-EVIL");
    let pin = pin_dir_handle(&root);
    let code = with_fault_plan(fast_reach_inplace_plan(), || {
        run_apply_args_with_digest(&args, &cfg, &mutating)
    });
    drop(pin);
    assert_eq!(code, 1);
    assert_eq!(mutating.calls(), 2);
    assert_eq!(std::fs::read(root.join("app.exe")).unwrap(), b"v1-exe");
    assert_eq!(std::fs::read(root.join("app.dll")).unwrap(), b"v1-dll");
    let fail = peek_apply_failure_info(&updates, "1.0.0", None, None).expect("failure receipt");
    assert_eq!(fail.kind, ApplyFailureKind::VerificationFailed);
    let log_text = std::fs::read_to_string(updates.join("apply.log")).unwrap();
    assert!(
        !log_text.contains("switching to in-place fallback"),
        "{log_text}"
    );
    std::fs::remove_dir_all(&sandbox).ok();

    // 4. Mid-hash tampering of prior root is non-blocking when staged is intact.
    let sandbox = temp_sandbox("inplace-prior-nonblock");
    let root = sandbox.join("App");
    let updates = sandbox.join("updates");
    let staged = beside(&root, "ready-v2");
    for d in [&root, &updates, &staged] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(root.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(root.join("app.dll"), b"v1-dll-orig").unwrap();
    std::fs::write(staged.join("app.exe"), b"v2-exe").unwrap();
    std::fs::write(staged.join("app.dll"), b"v2-dll-good").unwrap();

    let args = WindowsApplyArgs {
        wait: 0,
        cwd: sandbox.clone(),
        root: root.clone(),
        staged,
        exe: "app.exe".to_owned(),
        version: "2.0.0".to_owned(),
        sha256: "2".repeat(64),
        updates,
        relaunch: false,
        rest: Vec::new(),
    };
    // Calls 1-2 hash staged (exe, dll); call 3 starts hashing root/app.exe and alters root/app.dll.
    let mutating_prior = MutatingDigest::new(3, root.join("app.dll"), b"v1-dll-EDIT");
    let pin = pin_dir_handle(&root);
    let code = with_fault_plan(fast_reach_inplace_plan(), || {
        run_apply_args_with_digest(&args, &cfg, &mutating_prior)
    });
    drop(pin);
    assert_eq!(code, 0);
    assert_eq!(std::fs::read(root.join("app.dll")).unwrap(), b"v2-dll-good");
    std::fs::remove_dir_all(&sandbox).ok();

    // 5. Pinned InPlace rollback aborts before touching root when old_dir fails stamp upgrade.
    let sandbox = temp_sandbox("inplace-rb-abort");
    let root = sandbox.join("App");
    let updates = sandbox.join("updates");
    let old_dir = beside(&root, "old-9");
    let staged = beside(&root, "ready-v2");
    for d in [&root, &updates, &old_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(root.join("app.exe"), b"v2-live").unwrap();
    std::fs::write(old_dir.join("app.exe"), b"v1-prior").unwrap();
    let counter = CountingDigest::new();
    let prior_stamp = identify_for_swap_with(&old_dir, "app.exe", None, &counter).unwrap();
    std::thread::sleep(Duration::from_millis(25));
    std::fs::write(old_dir.join("app.exe"), b"v1-TAMPR").unwrap();
    let args = WindowsApplyArgs {
        wait: 0,
        cwd: sandbox.clone(),
        root: root.clone(),
        staged,
        exe: "app.exe".to_owned(),
        version: "2.0.0".to_owned(),
        sha256: "2".repeat(64),
        updates: updates.clone(),
        relaunch: true,
        rest: Vec::new(),
    };
    let log = ApplyLog::new(&updates);
    let pin = pin_dir_handle(&root);
    let rec = recover_post_publish_mismatch_with(
        &args,
        &old_dir,
        None,
        Some(&prior_stamp),
        None,
        &counter,
        &log,
    );
    drop(pin);
    assert_eq!(rec.status, PublishFailure::Unrestored);
    assert_eq!(rec.kind, ApplyFailureKind::RollbackFailed);
    assert!(!rec.relaunch_verified);
    assert_eq!(counter.calls(), 0);
    assert_eq!(std::fs::read(root.join("app.exe")).unwrap(), b"v2-live");
    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn os_has_txf_driver_does_not_require_standalone_txf_sys() {
    assert!(os_has_txf_driver());
}

#[test]
fn apply_timing_json_records_zero_dll_hashes_on_ntfs_and_counts_fallback() {
    use crate::apply::{build_windows_apply_argv, parse_windows_apply_argv};
    use crate::windows::handoff_spawn::read_ready_receipt_source;
    use crate::windows::supervisor::run_apply_args_inner;

    let sandbox = temp_sandbox("apply-timing");
    let root = sandbox.join("app");
    let updates = sandbox.join("updates");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::write(root.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(root.join("app.dll"), b"v1-dll").unwrap();

    let staged_v2 = beside(&root, "ready-v2");
    std::fs::create_dir_all(&staged_v2).unwrap();
    std::fs::write(staged_v2.join("app.exe"), b"v2-exe").unwrap();
    std::fs::write(staged_v2.join("app.dll"), b"v2-dll-payload").unwrap();

    let cfg = SupervisorConfig {
        companion_dll: Some("app.dll".to_owned()),
        on_post_publish_refresh: Some(Arc::new(|_| Ok(false))),
        ..Default::default()
    };
    let args_v2 = WindowsApplyArgs {
        wait: 0,
        cwd: sandbox.clone(),
        root: root.clone(),
        staged: staged_v2,
        exe: "app.exe".to_owned(),
        version: "2.0.0".to_owned(),
        sha256: "2".repeat(64),
        updates: updates.clone(),
        relaunch: false,
        rest: Vec::new(),
    };
    assert_eq!(
        parse_windows_apply_argv(&build_windows_apply_argv(&args_v2)),
        Some(args_v2.clone())
    );

    let counter = CountingDigest::new();
    let click_us = 1_700_000_000_111_222u64;
    let verify_us = 345u64;
    assert_eq!(
        run_apply_args_inner(&args_v2, &cfg, &counter, Some(click_us), Some(verify_us)),
        0
    );
    assert_eq!(counter.calls(), 0);

    let raw_v2 = std::fs::read_to_string(updates.join("apply-timing.json")).unwrap();
    let t2: rune_json::Value = rune_json::parse_owned(&raw_v2).unwrap();
    assert_eq!(t2["ok"].as_bool(), Some(true), "{raw_v2}");
    assert_eq!(t2["relaunch"].as_bool(), Some(false));
    assert_eq!(t2["version"].as_str(), Some("2.0.0"));
    assert!(t2["error"].is_null());
    assert_eq!(t2["click_epoch_us"].as_u64(), Some(click_us));
    assert_eq!(t2["verify_quick_us"].as_u64(), Some(verify_us));
    assert_eq!(t2["full_dll_hashes"].as_u64(), Some(0));
    assert_eq!(t2["full_hashes"].as_u64(), Some(0));
    assert!(
        matches!(t2["tx_mode"].as_str(), Some("transacted" | "plain-fallback")),
        "unexpected tx_mode: {raw_v2}"
    );
    assert!(t2["helper_age_us"].is_u64());
    assert!(t2["pre_wait_us"].is_u64());
    assert!(t2.get("warm_us").is_none());
    assert!(t2["lock_us"].is_u64());
    assert_eq!(t2["exit_wait_us"].as_u64(), Some(0));
    assert!(t2["identify_staged_us"].is_u64());
    assert!(t2["identify_prior_us"].is_u64());
    assert!(t2["place_us"].is_u64());
    assert!(t2["spawn_us"].is_null());
    assert!(t2["ready_wait_us"].is_null());
    assert_eq!(t2["ready_source"].as_str(), Some("unknown"));
    assert!(t2["apply_done_epoch_us"].is_u64());
    for mark in [
        "helper.entered",
        "helper.old_exited",
        "helper.staged_identified",
        "helper.prior_identified",
        "helper.swapped",
        "helper.finalized",
    ] {
        assert!(
            t2["marks_delta_us"][mark].is_u64(),
            "missing mark {mark} in {raw_v2}"
        );
    }

    // Legacy parent without telemetry env vars + FAT32/exFAT fallback (no FileIdInfo).
    let staged_v3 = beside(&root, "ready-v3");
    std::fs::create_dir_all(&staged_v3).unwrap();
    std::fs::write(staged_v3.join("app.exe"), b"v3-exe").unwrap();
    std::fs::write(staged_v3.join("app.dll"), b"v3-dll-payload").unwrap();
    let args_v3 = WindowsApplyArgs {
        staged: staged_v3,
        version: "3.0.0".to_owned(),
        sha256: "3".repeat(64),
        ..args_v2.clone()
    };
    assert_eq!(
        with_fault_plan(no_file_id_plan(), || {
            run_apply_args_inner(&args_v3, &cfg, &counter, None, None)
        }),
        0
    );
    let raw_v3 = std::fs::read_to_string(updates.join("apply-timing.json")).unwrap();
    let t3: rune_json::Value = rune_json::parse_owned(&raw_v3).unwrap();
    assert!(t3["click_epoch_us"].is_null());
    assert!(t3["verify_quick_us"].is_null());
    assert!(
        t3["full_dll_hashes"].as_u64().unwrap_or(0) >= 1,
        "expected >= 1 companion DLL hash on fallback: {raw_v3}"
    );
    assert!(
        t3["full_hashes"].as_u64().unwrap_or(0) >= 2,
        "expected >= 2 file hashes on fallback: {raw_v3}"
    );

    // Readiness receipt source extraction handles both annotated and legacy receipts.
    let ready_dir = sandbox.join("ready");
    let rec_new = rune_core::handoff::ReadyReceipt::new(101, "com.example.app", 12, "0.1.0");
    rec_new
        .write_in_with_source(Some(ready_dir.as_os_str()), Some("presented"))
        .unwrap()
        .unwrap();
    assert_eq!(
        read_ready_receipt_source(&ready_dir, ".101").as_deref(),
        Some("presented")
    );
    let rec_old = rune_core::handoff::ReadyReceipt::new(102, "com.example.app", 12, "0.1.0");
    rec_old
        .write_in(Some(ready_dir.as_os_str()))
        .unwrap()
        .unwrap();
    assert_eq!(
        read_ready_receipt_source(&ready_dir, ".102").as_deref(),
        Some("unknown")
    );

    // Best-effort timing write never fails an update when updates path is a regular file.
    let blocked_updates = sandbox.join("updates-file");
    std::fs::write(&blocked_updates, b"not-a-dir").unwrap();
    let staged_v4 = beside(&root, "ready-v4");
    std::fs::create_dir_all(&staged_v4).unwrap();
    std::fs::write(staged_v4.join("app.exe"), b"v4-exe").unwrap();
    std::fs::write(staged_v4.join("app.dll"), b"v4-dll-payload").unwrap();
    let args_v4 = WindowsApplyArgs {
        staged: staged_v4,
        updates: blocked_updates,
        version: "4.0.0".to_owned(),
        sha256: "4".repeat(64),
        ..args_v2
    };
    assert_eq!(run_apply_args_inner(&args_v4, &cfg, &counter, None, None), 0);

    std::fs::remove_dir_all(&sandbox).ok();
}
