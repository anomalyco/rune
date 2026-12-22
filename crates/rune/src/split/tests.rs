#[cfg(not(target_arch = "wasm32"))]
use core::ffi::c_void;
#[cfg(not(target_arch = "wasm32"))]
use core::mem::MaybeUninit;
#[cfg(not(target_arch = "wasm32"))]
use core::sync::atomic::{AtomicUsize, Ordering};
use std::cell::Cell;
use std::future::Future;
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rune_core::machine::Attempt;

use super::error::SplitError;
use super::hook;
#[cfg(not(target_arch = "wasm32"))]
use super::loader::{__SyncSplitFrame, __call_sync_split, __call_sync_split_args};
use super::loader::{
    BUILD_ID_LEN, CallerId, ChunkState, DEFAULT_SPLIT_DEADLINE, STALE_TEST_LOCK, SplitEffect,
    SplitLoader, ensure_loaded, is_valid_build_id, reset_stale_build, validate_chunk_build_id,
};

const MAIN_BUILD: &str = "0123456789abcdef";
const OLD_BUILD: &str = "fedcba9876543210";

fn poll_once<F: Future>(fut: Pin<&mut F>) -> Poll<F::Output> {
    let mut cx = Context::from_waker(Waker::noop());
    fut.poll(&mut cx)
}

fn block_ready<F: Future>(fut: F) -> F::Output {
    let mut fut = pin!(fut);
    match poll_once(fut.as_mut()) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("expected split future to resolve immediately"),
    }
}

fn collect_effects(effects: rune_core::machine::Effects<SplitEffect>) -> Vec<SplitEffect> {
    effects.into_iter().collect()
}

fn start_attempt(effects: &[SplitEffect]) -> Attempt {
    effects
        .iter()
        .find_map(|effect| match effect {
            SplitEffect::StartFetch { attempt, .. } => Some(*attempt),
            _ => None,
        })
        .expect("expected StartFetch effect")
}

#[test]
fn split_error_compact_size_and_display() {
    assert!(
        std::mem::size_of::<SplitError>() <= 5 * std::mem::size_of::<usize>(),
        "SplitError grew beyond 5 pointer words: {} bytes",
        std::mem::size_of::<SplitError>()
    );

    let net = SplitError::Fetch(0);
    let http = SplitError::Fetch(503);
    let compile = SplitError::Compile;
    let stale = SplitError::stale(MAIN_BUILD, OLD_BUILD);
    let timeout = SplitError::Timeout;

    assert!(net.to_string().contains("network error"));
    assert!(http.to_string().contains("HTTP 503"));
    assert!(compile.to_string().contains("compile"));
    assert!(stale.to_string().contains(MAIN_BUILD));
    assert!(stale.to_string().contains(OLD_BUILD));
    assert!(timeout.to_string().contains("timed out"));

    assert!(net.is_retryable());
    assert!(http.is_retryable());
    assert!(compile.is_retryable());
    assert!(timeout.is_retryable());
    assert!(!stale.is_retryable());

    let as_err: &dyn std::error::Error = &stale;
    assert!(as_err.source().is_none());
    assert_eq!(stale.clone(), SplitError::stale(MAIN_BUILD, OLD_BUILD));
}

#[test]
fn build_id_validation_enforces_16_lowercase_hex_and_fails_closed() {
    let _stale_guard = STALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_stale_build();
    assert_eq!(BUILD_ID_LEN, 16);
    assert!(is_valid_build_id(MAIN_BUILD));
    assert!(is_valid_build_id("deadbeefcafebabe"));
    assert!(is_valid_build_id("0000000000000000"));

    for bad in [
        "",
        "bad",
        "not-hex",
        "1234",
        "0123456789ABCDEF",
        "0123456789abcde",
        "0123456789abcdef0",
        "0123456789abcdeg",
        "0123456789abcd f",
    ] {
        assert!(
            !is_valid_build_id(bad),
            "malformed build_id `{bad}` must be rejected"
        );
        assert_eq!(
            validate_chunk_build_id(Some(MAIN_BUILD), Some(bad)),
            Err(SplitError::stale(MAIN_BUILD, bad))
        );
        assert_eq!(
            validate_chunk_build_id(None, Some(bad)),
            Err(SplitError::stale("", bad))
        );

        // Pure SplitLoader also enforces 16-lowercase-hex and rejects matching malformed IDs.
        let mut malformed_loader = SplitLoader::new(bad);
        let c = malformed_loader.next_caller();
        let start = collect_effects(malformed_loader.request(c, "editor", 0.0));
        let attempt = start_attempt(&start);
        let res = collect_effects(malformed_loader.complete("editor", attempt, bad));
        assert_eq!(
            res,
            vec![SplitEffect::Resolve {
                caller: c,
                chunk: Box::from("editor"),
                result: Err(SplitError::stale(bad, bad)),
            }],
            "SplitLoader must reject matching malformed build_id `{bad}` as Stale"
        );
        assert_eq!(malformed_loader.state("editor"), ChunkState::Unloaded);
    }

    assert_eq!(
        validate_chunk_build_id(Some(MAIN_BUILD), None),
        Err(SplitError::stale(MAIN_BUILD, ""))
    );
    assert_eq!(
        validate_chunk_build_id(None, None),
        Err(SplitError::stale("", ""))
    );
    assert_eq!(
        validate_chunk_build_id(Some("not-hex"), Some(MAIN_BUILD)),
        Err(SplitError::stale("not-hex", MAIN_BUILD))
    );
    assert_eq!(
        validate_chunk_build_id(Some(MAIN_BUILD), Some(OLD_BUILD)),
        Err(SplitError::stale(MAIN_BUILD, OLD_BUILD))
    );
    assert_eq!(
        validate_chunk_build_id(Some(MAIN_BUILD), Some(MAIN_BUILD)),
        Ok(Box::from(MAIN_BUILD))
    );
    assert_eq!(
        validate_chunk_build_id(None, Some(MAIN_BUILD)),
        Ok(Box::from(MAIN_BUILD))
    );
}

#[test]
fn loader_default_and_configurable_deadline() {
    assert_eq!(DEFAULT_SPLIT_DEADLINE, Duration::from_secs(15));

    let mut loader = SplitLoader::new(MAIN_BUILD);
    assert_eq!(loader.build_id(), MAIN_BUILD);
    assert_eq!(loader.deadline(), Duration::from_secs(15));
    assert_eq!(loader.state("editor"), ChunkState::Unloaded);

    loader.set_deadline(Duration::from_secs(4));
    assert_eq!(loader.deadline(), Duration::from_secs(4));

    let custom = SplitLoader::new(MAIN_BUILD).with_deadline(Duration::from_millis(2500));
    assert_eq!(custom.deadline(), Duration::from_millis(2500));
    assert!(format!("{custom:?}").contains(MAIN_BUILD));
}

#[test]
fn loader_deduplicates_concurrent_callers_onto_single_fetch() {
    let mut loader = SplitLoader::new(MAIN_BUILD);
    let callers: Vec<CallerId> = (0..5).map(|_| loader.next_caller()).collect();

    let first = collect_effects(loader.request(callers[0], "editor", 10.0));
    assert_eq!(first.len(), 2);
    let attempt = start_attempt(&first);
    assert_eq!(
        first,
        vec![
            SplitEffect::StartFetch {
                chunk: Box::from("editor"),
                attempt,
                deadline_at: 25.0,
            },
            SplitEffect::WakeAt {
                chunk: Box::from("editor"),
                attempt,
                deadline_at: 25.0,
            },
        ]
    );

    for (idx, &caller) in callers[1..].iter().enumerate() {
        let deduped = collect_effects(loader.request(caller, "editor", 10.5 + idx as f64));
        assert!(
            deduped.is_empty(),
            "concurrent request must not start a duplicate fetch"
        );
    }

    assert_eq!(
        loader.state("editor"),
        ChunkState::Loading {
            attempt,
            waiters: 5,
        }
    );
    assert_eq!(loader.in_flight_count(), 1);
    assert_eq!(loader.loaded_count(), 0);
    assert_eq!(loader.next_deadline(), Some(25.0));

    let resolved = collect_effects(loader.complete("editor", attempt, MAIN_BUILD));
    let expected: Vec<SplitEffect> = callers
        .into_iter()
        .map(|caller| SplitEffect::Resolve {
            caller,
            chunk: Box::from("editor"),
            result: Ok(()),
        })
        .collect();
    assert_eq!(resolved, expected);
    assert_eq!(loader.state("editor"), ChunkState::Loaded);
    assert!(loader.is_loaded("editor"));
    assert_eq!(loader.in_flight_count(), 0);
    assert_eq!(loader.loaded_count(), 1);
    assert_eq!(loader.next_deadline(), None);
}

#[test]
fn loader_already_loaded_is_o1_cache_hit() {
    let mut loader = SplitLoader::new(MAIN_BUILD);
    let c1 = loader.next_caller();
    let start = collect_effects(loader.request(c1, "charts", 0.0));
    let attempt = start_attempt(&start);
    let completed = collect_effects(loader.complete("charts", attempt, MAIN_BUILD));
    assert_eq!(completed.len(), 1);

    let c2 = loader.next_caller();
    let hit = collect_effects(loader.request(c2, "charts", 99.0));
    assert_eq!(
        hit,
        vec![SplitEffect::Resolve {
            caller: c2,
            chunk: Box::from("charts"),
            result: Ok(()),
        }]
    );
    assert_eq!(loader.in_flight_count(), 0);
}

#[test]
fn loader_deadline_expiry_times_out_and_resets_for_retry() {
    let mut loader = SplitLoader::new(MAIN_BUILD).with_deadline(Duration::from_secs(5));
    let c1 = loader.next_caller();
    let c2 = loader.next_caller();

    let start = collect_effects(loader.request(c1, "charts", 10.0));
    let attempt1 = start_attempt(&start);
    assert!(collect_effects(loader.request(c2, "charts", 12.0)).is_empty());

    assert!(collect_effects(loader.tick(14.999)).is_empty());
    assert_eq!(
        loader.state("charts"),
        ChunkState::Loading {
            attempt: attempt1,
            waiters: 2,
        }
    );

    let timed_out = collect_effects(loader.tick(15.0));
    assert_eq!(
        timed_out,
        vec![
            SplitEffect::Resolve {
                caller: c1,
                chunk: Box::from("charts"),
                result: Err(SplitError::Timeout),
            },
            SplitEffect::Resolve {
                caller: c2,
                chunk: Box::from("charts"),
                result: Err(SplitError::Timeout),
            },
        ]
    );
    assert_eq!(loader.state("charts"), ChunkState::Unloaded);

    // Late completion for the timed-out attempt must be ignored.
    assert!(collect_effects(loader.complete("charts", attempt1, MAIN_BUILD)).is_empty());
    assert_eq!(loader.state("charts"), ChunkState::Unloaded);

    // Subsequent call retries with a fresh attempt token and succeeds.
    let c3 = loader.next_caller();
    let retry = collect_effects(loader.request(c3, "charts", 20.0));
    let attempt2 = start_attempt(&retry);
    assert_ne!(attempt1, attempt2);
    let ok = collect_effects(loader.complete("charts", attempt2, MAIN_BUILD));
    assert_eq!(
        ok,
        vec![SplitEffect::Resolve {
            caller: c3,
            chunk: Box::from("charts"),
            result: Ok(()),
        }]
    );
    assert!(loader.is_loaded("charts"));
}

#[test]
fn loader_build_id_mismatch_returns_stale_and_resets() {
    let _stale_guard = STALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_stale_build();
    let mut loader = SplitLoader::new(MAIN_BUILD);
    let c1 = loader.next_caller();
    let c2 = loader.next_caller();

    let start = collect_effects(loader.request(c1, "settings", 1.0));
    let attempt = start_attempt(&start);
    assert!(collect_effects(loader.request(c2, "settings", 1.5)).is_empty());

    let stale = collect_effects(loader.complete("settings", attempt, OLD_BUILD));
    let expected_err = SplitError::stale(MAIN_BUILD, OLD_BUILD);
    assert_eq!(
        stale,
        vec![
            SplitEffect::Resolve {
                caller: c1,
                chunk: Box::from("settings"),
                result: Err(expected_err.clone()),
            },
            SplitEffect::Resolve {
                caller: c2,
                chunk: Box::from("settings"),
                result: Err(expected_err),
            },
        ]
    );
    assert_eq!(loader.state("settings"), ChunkState::Unloaded);

    let c3 = loader.next_caller();
    let retry = collect_effects(loader.request(c3, "settings", 2.0));
    let attempt2 = start_attempt(&retry);
    let ok = collect_effects(loader.complete("settings", attempt2, MAIN_BUILD));
    assert_eq!(
        ok,
        vec![SplitEffect::Resolve {
            caller: c3,
            chunk: Box::from("settings"),
            result: Ok(()),
        }]
    );
    assert!(loader.is_loaded("settings"));
}

#[test]
fn loader_retries_after_transient_fetch_and_compile_failures() {
    let mut loader = SplitLoader::new(MAIN_BUILD);

    for err in [SplitError::Fetch(502), SplitError::Compile] {
        let caller = loader.next_caller();
        let start = collect_effects(loader.request(caller, "pdf", 0.0));
        let attempt = start_attempt(&start);
        let failed = collect_effects(loader.fail("pdf", attempt, err.clone()));
        assert_eq!(
            failed,
            vec![SplitEffect::Resolve {
                caller,
                chunk: Box::from("pdf"),
                result: Err(err),
            }]
        );
        assert_eq!(loader.state("pdf"), ChunkState::Unloaded);
    }

    let caller = loader.next_caller();
    let start = collect_effects(loader.request(caller, "pdf", 5.0));
    let attempt = start_attempt(&start);
    let ok = collect_effects(loader.complete("pdf", attempt, MAIN_BUILD));
    assert_eq!(
        ok,
        vec![SplitEffect::Resolve {
            caller,
            chunk: Box::from("pdf"),
            result: Ok(()),
        }]
    );
    assert!(loader.is_loaded("pdf"));
}

#[test]
fn loader_ignores_stale_attempt_tokens_and_orders_simultaneous_timeouts() {
    let mut loader = SplitLoader::new(MAIN_BUILD).with_deadline(Duration::from_secs(3));
    let c_beta = loader.next_caller();
    let c_alpha = loader.next_caller();

    let s_beta = collect_effects(loader.request(c_beta, "beta", 2.0));
    let a_beta = start_attempt(&s_beta);
    let s_alpha = collect_effects(loader.request(c_alpha, "alpha", 2.0));
    assert_eq!(s_alpha.len(), 2);

    // Wrong attempt token must not disturb an in-flight chunk.
    let bogus = Attempt(999);
    assert!(collect_effects(loader.fail("beta", bogus, SplitError::Compile)).is_empty());
    assert!(collect_effects(loader.complete("beta", bogus, MAIN_BUILD)).is_empty());
    assert_eq!(
        loader.state("beta"),
        ChunkState::Loading {
            attempt: a_beta,
            waiters: 1,
        }
    );

    // Simultaneous expiry resolves in deterministic alphabetical chunk order.
    let expired = collect_effects(loader.tick(5.0));
    assert_eq!(
        expired,
        vec![
            SplitEffect::Resolve {
                caller: c_alpha,
                chunk: Box::from("alpha"),
                result: Err(SplitError::Timeout),
            },
            SplitEffect::Resolve {
                caller: c_beta,
                chunk: Box::from("beta"),
                result: Err(SplitError::Timeout),
            },
        ]
    );
}

#[test]
fn hook_dispatch_runs_directly_without_hook_and_short_circuits_on_error() {
    assert!(!hook::is_installed());
    let direct = block_ready(hook::dispatch("editor", || async { 42_u32 }));
    assert_eq!(direct, Ok(42));
    assert_eq!(block_ready(ensure_loaded("editor")), Ok(()));

    let body_ran = Rc::new(Cell::new(false));
    {
        let _outer = hook::install(|name| {
            if name == "editor" {
                Err(SplitError::Fetch(503))
            } else {
                Ok(())
            }
        });
        assert!(hook::is_installed());

        let flag = Rc::clone(&body_ran);
        let res = block_ready(hook::dispatch("editor", move || async move {
            flag.set(true);
            7_u32
        }));
        assert_eq!(res, Err(SplitError::Fetch(503)));
        assert!(!body_ran.get(), "body must not run when split hook fails");

        // Nested hook overrides outer hook and restores it on drop.
        {
            let _inner = hook::install(|_| Err(SplitError::Timeout));
            let res = block_ready(hook::dispatch("other", || async { 9_u32 }));
            assert_eq!(res, Err(SplitError::Timeout));
        }

        let res = block_ready(hook::dispatch("other", || async { 9_u32 }));
        assert_eq!(res, Ok(9));
    }
    assert!(!hook::is_installed());
}

#[test]
fn hook_dispatch_supports_async_pending_gate() {
    struct GateFuture(Rc<Cell<Option<Result<(), SplitError>>>>);

    impl Future for GateFuture {
        type Output = Result<(), SplitError>;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            match self.0.take() {
                Some(res) => Poll::Ready(res),
                None => Poll::Pending,
            }
        }
    }

    let gate = Rc::new(Cell::new(None));
    let gate_hook = Rc::clone(&gate);
    let _guard = hook::install_async(move |_name| GateFuture(Rc::clone(&gate_hook)));

    let body_ran = Rc::new(Cell::new(false));
    let flag = Rc::clone(&body_ran);
    let mut fut = pin!(hook::dispatch("heavy", move || async move {
        flag.set(true);
        "ready"
    }));

    assert_eq!(poll_once(fut.as_mut()), Poll::Pending);
    assert!(!body_ran.get());

    gate.set(Some(Ok(())));
    assert_eq!(poll_once(fut.as_mut()), Poll::Ready(Ok("ready")));
    assert!(body_ran.get());
}

#[cfg(feature = "split")]
#[crate::split("test_chunk")]
async fn sample_split_fn(mut a: u32, (b, c): (u32, u32)) -> u32 {
    a += b;
    a + c
}

#[cfg(feature = "split")]
#[test]
fn expanded_split_macro_routes_through_hook_dispatch() {
    // Zero-hook fast path runs the body directly and wraps T in Ok(T).
    assert_eq!(block_ready(sample_split_fn(10, (20, 12))), Ok(42));

    // Scoped hook intercepts the logical chunk name and short-circuits on error.
    let seen = Rc::new(Cell::new(None));
    let seen_hook = Rc::clone(&seen);
    {
        let _guard = hook::install(move |name| {
            seen_hook.set(Some(name));
            Err(SplitError::Fetch(503))
        });
        assert_eq!(
            block_ready(sample_split_fn(1, (2, 3))),
            Err(SplitError::Fetch(503))
        );
    }
    assert_eq!(seen.get(), Some("test_chunk"));

    // After the guard drops, direct execution resumes cleanly.
    assert_eq!(block_ready(sample_split_fn(3, (4, 5))), Ok(12));
}

#[test]
fn loader_prefetch_coalesces_foreground_requests_and_skips_empty_or_active_chunks() {
    let mut loader = SplitLoader::new(MAIN_BUILD).with_deadline(Duration::from_secs(10));

    // Empty chunk name is a strict O(1) no-op.
    assert!(collect_effects(loader.prefetch("", 1.0)).is_empty());
    assert_eq!(loader.in_flight_count(), 0);

    // First prefetch starts one fenced fetch with zero waiters.
    let fx1 = collect_effects(loader.prefetch("inspector", 1.0));
    let attempt = start_attempt(&fx1);
    assert_eq!(
        fx1,
        vec![
            SplitEffect::StartFetch {
                chunk: Box::from("inspector"),
                attempt,
                deadline_at: 11.0,
            },
            SplitEffect::WakeAt {
                chunk: Box::from("inspector"),
                attempt,
                deadline_at: 11.0,
            },
        ]
    );
    assert_eq!(
        loader.state("inspector"),
        ChunkState::Loading {
            attempt,
            waiters: 0
        }
    );

    // Duplicate prefetch while loading is a strict O(1) no-op.
    assert!(collect_effects(loader.prefetch("inspector", 2.0)).is_empty());
    assert_eq!(loader.in_flight_count(), 1);

    // Foreground request coalesces cleanly onto the in-flight prefetch without starting a fetch.
    let c1 = loader.next_caller();
    assert!(collect_effects(loader.request(c1, "inspector", 2.5)).is_empty());
    assert_eq!(
        loader.state("inspector"),
        ChunkState::Loading {
            attempt,
            waiters: 1
        }
    );

    // Completing the prefetched attempt resolves the coalesced foreground caller and caches Loaded.
    let done = collect_effects(loader.complete("inspector", attempt, MAIN_BUILD));
    assert_eq!(
        done,
        vec![SplitEffect::Resolve {
            caller: c1,
            chunk: Box::from("inspector"),
            result: Ok(()),
        }]
    );
    assert!(loader.is_loaded("inspector"));

    // Prefetching an already-loaded chunk is a strict O(1) no-op.
    assert!(collect_effects(loader.prefetch("inspector", 3.0)).is_empty());
}

#[test]
fn loader_prefetch_without_waiters_caches_on_success_and_resets_cleanly_on_failure_or_timeout() {
    let mut loader = SplitLoader::new(MAIN_BUILD).with_deadline(Duration::from_secs(5));

    // Background prefetch completes before any foreground caller asks -> immediate cache hit later.
    let fx_ok = collect_effects(loader.prefetch("charts", 0.0));
    let a_ok = start_attempt(&fx_ok);
    assert!(collect_effects(loader.complete("charts", a_ok, MAIN_BUILD)).is_empty());
    assert!(loader.is_loaded("charts"));
    let c1 = loader.next_caller();
    assert_eq!(
        collect_effects(loader.request(c1, "charts", 1.0)),
        vec![SplitEffect::Resolve {
            caller: c1,
            chunk: Box::from("charts"),
            result: Ok(()),
        }]
    );

    // Failed prefetch emits no Resolve effects and resets to Unloaded so a later request retries.
    let fx_fail = collect_effects(loader.prefetch("settings", 2.0));
    let a_fail = start_attempt(&fx_fail);
    assert!(collect_effects(loader.fail("settings", a_fail, SplitError::Fetch(503))).is_empty());
    assert_eq!(loader.state("settings"), ChunkState::Unloaded);

    // Timed-out prefetch also emits no Resolve effects and resets to Unloaded.
    let fx_timeout = collect_effects(loader.prefetch("settings", 3.0));
    let _a_timeout = start_attempt(&fx_timeout);
    assert!(collect_effects(loader.tick(8.0)).is_empty());
    assert_eq!(loader.state("settings"), ChunkState::Unloaded);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[allow(unsafe_code)]
fn sync_split_zero_arg_handles_values_unit_zst_drop_and_errors() {
    static UNIT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static OUT_DROPS: AtomicUsize = AtomicUsize::new(0);
    static ERR_CALLS: AtomicUsize = AtomicUsize::new(0);

    #[repr(align(16))]
    #[derive(Debug, PartialEq, Eq)]
    struct AlignedZst;

    #[derive(Debug, PartialEq, Eq)]
    struct DropOut(u32);
    impl Drop for DropOut {
        fn drop(&mut self) {
            OUT_DROPS.fetch_add(1, Ordering::SeqCst);
        }
    }

    unsafe extern "C" fn write_u32(out: *mut c_void) -> *mut c_void {
        // SAFETY: caller passes a valid, aligned `*mut u32` stack slot.
        unsafe { out.cast::<u32>().write(42) };
        core::ptr::null_mut()
    }

    unsafe extern "C" fn write_unit(out: *mut c_void) -> *mut c_void {
        UNIT_CALLS.fetch_add(1, Ordering::SeqCst);
        // SAFETY: caller passes a valid, aligned `*mut ()` slot.
        unsafe { out.cast::<()>().write(()) };
        core::ptr::null_mut()
    }

    unsafe extern "C" fn write_zst(out: *mut c_void) -> *mut c_void {
        assert_eq!(out.addr() % align_of::<AlignedZst>(), 0);
        // SAFETY: caller passes a valid, 16-byte-aligned `*mut AlignedZst` slot.
        unsafe { out.cast::<AlignedZst>().write(AlignedZst) };
        core::ptr::null_mut()
    }

    unsafe extern "C" fn write_drop(out: *mut c_void) -> *mut c_void {
        ERR_CALLS.fetch_add(1, Ordering::SeqCst);
        // SAFETY: caller passes a valid, aligned `*mut DropOut` slot.
        unsafe { out.cast::<DropOut>().write(DropOut(77)) };
        core::ptr::null_mut()
    }

    // SAFETY: `write_u32` matches the zero-arg out-pointer contract for `u32`.
    let fut_u32 = unsafe { __call_sync_split::<u32>("z", write_u32) };
    assert_eq!(block_ready(fut_u32), Ok(42));
    // SAFETY: `write_unit` initializes `()` before returning.
    let fut_unit = unsafe { __call_sync_split::<()>("z", write_unit) };
    assert_eq!(block_ready(fut_unit), Ok(()));
    assert_eq!(UNIT_CALLS.load(Ordering::SeqCst), 1);
    // SAFETY: `write_zst` initializes `AlignedZst` after checking alignment.
    let fut_zst = unsafe { __call_sync_split::<AlignedZst>("z", write_zst) };
    assert_eq!(block_ready(fut_zst), Ok(AlignedZst));

    // SAFETY: `write_drop` writes an initialized `DropOut`.
    let fut_drop = unsafe { __call_sync_split::<DropOut>("z", write_drop) };
    let out = block_ready(fut_drop).expect("drop output should succeed");
    assert_eq!(out.0, 77);
    assert_eq!(OUT_DROPS.load(Ordering::SeqCst), 0);
    drop(out);
    assert_eq!(OUT_DROPS.load(Ordering::SeqCst), 1);

    let calls_before = ERR_CALLS.load(Ordering::SeqCst);
    let _guard = hook::install(|_| Err(SplitError::Fetch(503)));
    // SAFETY: when `ensure_loaded` fails, `write_drop` is never invoked and `out` is not read.
    let fut_err = unsafe { __call_sync_split::<DropOut>("z", write_drop) };
    let err = block_ready(fut_err);
    assert_eq!(err, Err(SplitError::Fetch(503)));
    assert_eq!(ERR_CALLS.load(Ordering::SeqCst), calls_before);
    assert_eq!(OUT_DROPS.load(Ordering::SeqCst), 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[allow(unsafe_code)]
fn sync_split_args_transfers_drop_types_and_drops_args_on_error_or_cancel() {
    static ARG_DROPS: AtomicUsize = AtomicUsize::new(0);
    static OUT_DROPS: AtomicUsize = AtomicUsize::new(0);
    static CALLS: AtomicUsize = AtomicUsize::new(0);

    #[repr(align(16))]
    struct AlignedZst;

    #[derive(Debug, PartialEq, Eq)]
    struct DropArg(u32);
    impl Drop for DropArg {
        fn drop(&mut self) {
            ARG_DROPS.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct DropOut(u32);
    impl Drop for DropOut {
        fn drop(&mut self) {
            OUT_DROPS.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct NeverReady;
    impl Future for NeverReady {
        type Output = Result<(), SplitError>;
        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Pending
        }
    }

    unsafe extern "C" fn add_entry(raw: *mut c_void) -> *mut c_void {
        CALLS.fetch_add(1, Ordering::SeqCst);
        let frame = raw.cast::<__SyncSplitFrame<(DropArg, u32), DropOut>>();
        // SAFETY: caller passes an aligned frame with initialized `args`; raw projection avoids
        // creating intermediate references that would narrow write provenance over `out`.
        let (arg, bonus) = unsafe { (&raw const (*frame).args).read().assume_init() };
        let sum = arg.0 + bonus;
        drop(arg);
        // SAFETY: `frame.out` is exclusively writable and uninitialized.
        unsafe { (&raw mut (*frame).out).write(MaybeUninit::new(DropOut(sum))) };
        core::ptr::null_mut()
    }

    unsafe extern "C" fn zst_unit_entry(raw: *mut c_void) -> *mut c_void {
        type Frame = __SyncSplitFrame<(AlignedZst,), ()>;
        assert_eq!(raw.addr() % align_of::<Frame>(), 0);
        let frame = raw.cast::<Frame>();
        // SAFETY: caller passes an aligned frame with initialized `args`.
        let (_z,) = unsafe { (&raw const (*frame).args).read().assume_init() };
        // SAFETY: `frame.out` is exclusively writable.
        unsafe { (&raw mut (*frame).out).write(MaybeUninit::new(())) };
        core::ptr::null_mut()
    }

    // SAFETY: `add_entry` moves `(DropArg, u32)` out once and initializes `DropOut`.
    let fut_add = unsafe {
        __call_sync_split_args::<(DropArg, u32), DropOut>("a", (DropArg(10), 32), add_entry)
    };
    let out = block_ready(fut_add).expect("args call should succeed");
    assert_eq!(out.0, 42);
    assert_eq!(ARG_DROPS.load(Ordering::SeqCst), 1);
    assert_eq!(OUT_DROPS.load(Ordering::SeqCst), 0);
    drop(out);
    assert_eq!(OUT_DROPS.load(Ordering::SeqCst), 1);

    // SAFETY: `zst_unit_entry` matches `__SyncSplitFrame<(AlignedZst,), ()>`.
    let fut_zst =
        unsafe { __call_sync_split_args::<(AlignedZst,), ()>("a", (AlignedZst,), zst_unit_entry) };
    assert_eq!(block_ready(fut_zst), Ok(()));

    let calls_before = CALLS.load(Ordering::SeqCst);
    {
        let _guard = hook::install(|_| Err(SplitError::Timeout));
        // SAFETY: load failure returns before calling `add_entry` and drops owned `DropArg`.
        let fut_err = unsafe {
            __call_sync_split_args::<(DropArg, u32), DropOut>("a", (DropArg(5), 1), add_entry)
        };
        assert_eq!(block_ready(fut_err), Err(SplitError::Timeout));
    }
    assert_eq!(CALLS.load(Ordering::SeqCst), calls_before);
    assert_eq!(ARG_DROPS.load(Ordering::SeqCst), 2);
    assert_eq!(OUT_DROPS.load(Ordering::SeqCst), 1);

    {
        let _guard = hook::install_async(|_| NeverReady);
        // SAFETY: cancelling while pending never invokes `add_entry` and drops owned `DropArg`.
        let fut_pending = unsafe {
            __call_sync_split_args::<(DropArg, u32), DropOut>("a", (DropArg(7), 2), add_entry)
        };
        let mut fut = pin!(fut_pending);
        assert_eq!(poll_once(fut.as_mut()), Poll::Pending);
        assert_eq!(ARG_DROPS.load(Ordering::SeqCst), 2);
    }
    assert_eq!(CALLS.load(Ordering::SeqCst), calls_before);
    assert_eq!(ARG_DROPS.load(Ordering::SeqCst), 3);
    assert_eq!(OUT_DROPS.load(Ordering::SeqCst), 1);
}
