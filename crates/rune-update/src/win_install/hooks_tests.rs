use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use super::{
    BEFORE_REMOVE_MARKER, BeforeRemoveFn, BeforeRemoveOutcome, DEFAULT_BEFORE_REMOVE_TIMEOUT,
    InstallHooks, UninstallContext, run_before_remove,
};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(tag: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-before-remove-{tag}-{}-{seq}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn marker(&self) -> PathBuf {
        self.0.join(BEFORE_REMOVE_MARKER)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

#[allow(clippy::disallowed_methods)] // `win_install::hooks` has zero `rune-core` dependency
fn monotonic_now() -> Instant {
    Instant::now()
}

#[test]
fn defaults_match_15s_timeout_and_skipped_when_unset() {
    let dir = TempRoot::new("defaults");
    let marker = dir.marker();
    let hooks = InstallHooks::default();
    assert!(hooks.before_remove.is_none());
    assert_eq!(hooks.before_remove_timeout, Duration::from_secs(15));
    assert_eq!(hooks.before_remove_timeout, DEFAULT_BEFORE_REMOVE_TIMEOUT);
    assert!(format!("{hooks:?}").contains("None"));

    let outcome = run_before_remove(
        hooks.before_remove.as_ref(),
        dir.path(),
        &marker,
        false,
        false,
        hooks.before_remove_timeout,
    );
    assert_eq!(outcome, BeforeRemoveOutcome::Skipped);
    assert!(
        !marker.exists(),
        "unset callback must not create an attempt marker"
    );
}

#[test]
fn runs_once_with_exact_context_flags_and_joins_before_returning() {
    for (idx, (purge, quiet)) in [(false, false), (true, false), (false, true), (true, true)]
        .into_iter()
        .enumerate()
    {
        let dir = TempRoot::new(&format!("ctx-{idx}"));
        let marker = dir.marker();
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(Mutex::new(None::<(PathBuf, bool, bool, bool)>));
        let dropped = Arc::new(AtomicBool::new(false));

        struct DropMarker(Arc<AtomicBool>);
        impl Drop for DropMarker {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let calls_c = Arc::clone(&calls);
        let observed_c = Arc::clone(&observed);
        let marker_c = marker.clone();
        let drop_guard = DropMarker(Arc::clone(&dropped));
        let cb: BeforeRemoveFn = Arc::new(move |ctx: &UninstallContext<'_>| {
            let _keep = &drop_guard;
            calls_c.fetch_add(1, Ordering::SeqCst);
            *observed_c.lock().unwrap() = Some((
                ctx.root.to_path_buf(),
                ctx.purge,
                ctx.quiet,
                marker_c.is_file(),
            ));
            Ok(())
        });

        let hooks = InstallHooks::new()
            .with_before_remove(cb)
            .with_before_remove_timeout(Duration::from_secs(2));
        assert!(format!("{hooks:?}").contains("<fn>"));

        let outcome = run_before_remove(
            hooks.before_remove.as_ref(),
            dir.path(),
            &marker,
            purge,
            quiet,
            hooks.before_remove_timeout,
        );
        assert_eq!(outcome, BeforeRemoveOutcome::Completed);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            observed.lock().unwrap().as_ref(),
            Some(&(dir.path().to_path_buf(), purge, quiet, true)),
            "marker must exist on disk before callback body runs"
        );
        // Drop the `InstallHooks` copy so only the worker thread could still hold `drop_guard`;
        // joining on completion guarantees the worker dropped its clone before `run_before_remove`
        // returned.
        drop(hooks);
        assert!(
            dropped.load(Ordering::SeqCst),
            "worker thread should drop callback resources before returning"
        );
    }
}

#[test]
fn retry_skips_callback_when_attempt_marker_already_exists() {
    let dir = TempRoot::new("retry-skip");
    let marker = dir.marker();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let cb: BeforeRemoveFn = Arc::new(move |_| {
        calls_c.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });

    // First attempt writes the marker and executes the callback once.
    assert_eq!(
        run_before_remove(
            Some(&cb),
            dir.path(),
            &marker,
            false,
            true,
            Duration::from_secs(2),
        ),
        BeforeRemoveOutcome::Completed
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(marker.is_file());

    // A subsequent retry (e.g. if `remove_dir` failed transiently after callback ran) skips the
    // callback instead of running it a second time.
    assert_eq!(
        run_before_remove(
            Some(&cb),
            dir.path(),
            &marker,
            false,
            true,
            Duration::from_secs(2),
        ),
        BeforeRemoveOutcome::SkippedPreviousAttempt
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Simulating an earlier `panic = "abort"` attempt that left the marker on disk: the retry
    // skips even a panicking callback so uninstall can finish removing the app.
    let abort_dir = TempRoot::new("aborted-retry");
    let abort_marker = abort_dir.marker();
    fs::write(&abort_marker, b"before_remove attempted\n").expect("seed prior marker");
    let panicking_calls = Arc::new(AtomicUsize::new(0));
    let panicking_calls_c = Arc::clone(&panicking_calls);
    let panicking: BeforeRemoveFn = Arc::new(move |_| {
        panicking_calls_c.fetch_add(1, Ordering::SeqCst);
        panic!("must not run on retry after aborted attempt");
    });
    assert_eq!(
        run_before_remove(
            Some(&panicking),
            abort_dir.path(),
            &abort_marker,
            true,
            true,
            Duration::from_secs(2),
        ),
        BeforeRemoveOutcome::SkippedPreviousAttempt
    );
    assert_eq!(panicking_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn returning_err_is_captured_without_failing_caller() {
    let dir = TempRoot::new("err");
    let marker = dir.marker();
    let cb: BeforeRemoveFn = Arc::new(|ctx| {
        Err(format!(
            "cannot remove native host for {}",
            ctx.root.display()
        ))
    });
    let outcome = run_before_remove(
        Some(&cb),
        dir.path(),
        &marker,
        true,
        false,
        Duration::from_secs(2),
    );
    assert_eq!(
        outcome,
        BeforeRemoveOutcome::Failed(format!(
            "cannot remove native host for {}",
            dir.path().display()
        ))
    );
    assert!(marker.is_file());
}

#[test]
fn panicking_callbacks_are_caught_across_payload_types() {
    let dir1 = TempRoot::new("panic-str");
    let str_panic: BeforeRemoveFn = Arc::new(|_| panic!("boom-str"));
    assert_eq!(
        run_before_remove(
            Some(&str_panic),
            dir1.path(),
            &dir1.marker(),
            false,
            true,
            Duration::from_secs(2),
        ),
        BeforeRemoveOutcome::Panicked("boom-str".to_owned())
    );

    let dir2 = TempRoot::new("panic-string");
    let string_panic: BeforeRemoveFn = Arc::new(|ctx| panic!("boom-{}", ctx.purge));
    assert_eq!(
        run_before_remove(
            Some(&string_panic),
            dir2.path(),
            &dir2.marker(),
            true,
            false,
            Duration::from_secs(2),
        ),
        BeforeRemoveOutcome::Panicked("boom-true".to_owned())
    );

    let dir3 = TempRoot::new("panic-any");
    let non_string_panic: BeforeRemoveFn = Arc::new(|_| std::panic::panic_any(42u32));
    assert_eq!(
        run_before_remove(
            Some(&non_string_panic),
            dir3.path(),
            &dir3.marker(),
            false,
            false,
            Duration::from_secs(2),
        ),
        BeforeRemoveOutcome::Panicked("non-string panic payload".to_owned())
    );
}

#[test]
fn hanging_callback_times_out_promptly_and_allows_uninstall_to_continue() {
    let dir = TempRoot::new("hang");
    let marker = dir.marker();
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (unblock_tx, unblock_rx) = mpsc::channel::<()>();
    let unblock_rx = Mutex::new(unblock_rx);

    let cb: BeforeRemoveFn = Arc::new(move |_| {
        started_tx.send(()).ok();
        unblock_rx.lock().unwrap().recv().ok();
        Ok(())
    });

    let timeout = Duration::from_millis(60);
    let start = monotonic_now();
    let outcome = run_before_remove(Some(&cb), dir.path(), &marker, false, true, timeout);
    let elapsed = start.elapsed();

    assert_eq!(outcome, BeforeRemoveOutcome::TimedOut);
    assert!(marker.is_file());
    assert!(
        started_rx.recv_timeout(Duration::from_secs(1)).is_ok(),
        "callback worker should have started before timing out"
    );
    assert!(
        elapsed >= Duration::from_millis(40) && elapsed < Duration::from_secs(2),
        "expected timeout near {} ms, got {:?}",
        timeout.as_millis(),
        elapsed
    );

    // Release the detached test worker thread so the test process exits cleanly.
    drop(unblock_tx);
}
