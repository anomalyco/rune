use std::cell::Cell;
use std::sync::Mutex;
use std::time::Duration;

use super::heap_trim::{
    HeapSample, MACOS_QUIET_MIN_GAP, MacosCoordinatorState, PROBE_SIZE, PostCompileTrim,
    ProbeCache, ProbeOutcome, ProbeSizes, TRIM_MIN_GAP, TrimEffect, TrimEvent, TrimState,
    env_allows_trim, maybe_trim_heap, maybe_trim_heap_post_compile, probe_glibc_samples,
    probe_glibc_tiers, probe_glibc_used, quiet_window_elapsed, set_trim_c_heap, set_trim_enabled,
    step, test_support, trim_c_heap_enabled, trim_enabled, uses_glibc_allocator,
};
use super::rest::{self, REST_AFTER, Rest, RestEffect, RestEvent};

static OPT_OUT_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn trim_state_first_rest_trims_concurrent_coalesces_and_respects_30s_cooldown() {
    let t0 = crate::time::now();
    let mut state = TrimState::default();

    // First rest triggers one trim.
    let eff: Vec<_> = step(&mut state, TrimEvent::Rested { now: t0 }).into_iter().collect();
    assert_eq!(eff, vec![TrimEffect::Trim]);
    assert_eq!(state, TrimState::Running);

    // Multiple windows / overlays resting while already running coalesce into zero extra trims.
    let eff2 = step(&mut state, TrimEvent::Rested { now: t0 + Duration::from_millis(5) });
    assert!(eff2.is_empty());
    let eff3 = step(&mut state, TrimEvent::Rested { now: t0 + Duration::from_secs(60) });
    assert!(eff3.is_empty());

    // Completion returns to Idle with last_done stamped.
    let t_done = t0 + Duration::from_millis(10);
    let eff_fin = step(&mut state, TrimEvent::Finished { now: t_done });
    assert!(eff_fin.is_empty());
    assert_eq!(state, TrimState::Idle { last_done: Some(t_done) });

    // Straggler Finished while Idle is ignored.
    assert!(step(&mut state, TrimEvent::Finished { now: t_done + Duration::from_secs(1) }).is_empty());

    // Repeat rest inside 30 s cooldown skips.
    let just_before = t_done + TRIM_MIN_GAP - Duration::from_millis(1);
    assert!(step(&mut state, TrimEvent::Rested { now: just_before }).is_empty());
    assert_eq!(state, TrimState::Idle { last_done: Some(t_done) });

    // Repeat rest at/after 30 s trims again.
    let at_boundary = t_done + TRIM_MIN_GAP;
    assert_eq!(
        step(&mut state, TrimEvent::Rested { now: at_boundary }).into_iter().collect::<Vec<_>>(),
        vec![TrimEffect::Trim]
    );
    assert_eq!(state, TrimState::Running);
}

#[test]
fn rest_triggers_trim_once_and_arms_no_periodic_idle_timer() {
    let t0 = crate::time::now();
    let mut rest_state = Rest::default();
    let mut trim_state = TrimState::default();

    // Frame drawn -> deadline set to t0 + REST_AFTER.
    assert!(rest::step(&mut rest_state, RestEvent::Drew { now: t0, low: false }).is_empty());
    assert_eq!(rest_state.deadline(), Some(t0 + REST_AFTER));

    // At REST_AFTER, Rest fires GiveBackUnused once -> TrimState triggers Trim once.
    let rest_eff: Vec<_> = rest::step(&mut rest_state, RestEvent::Woke { now: t0 + REST_AFTER }).into_iter().collect();
    assert_eq!(rest_eff, vec![RestEffect::GiveBackUnused]);
    assert_eq!(rest_state.deadline(), None, "idle window must arm no periodic timer");

    let mut trims = 0usize;
    for _ in rest_eff {
        if !step(&mut trim_state, TrimEvent::Rested { now: t0 + REST_AFTER }).is_empty() {
            trims += 1;
            let _ = step(
                &mut trim_state,
                TrimEvent::Finished { now: t0 + REST_AFTER + Duration::from_millis(4) },
            );
        }
    }
    assert_eq!(trims, 1);

    // Even minutes later while idle, waking Rest does nothing and triggers zero additional trims.
    for mins in 1..=5 {
        let later = t0 + REST_AFTER + Duration::from_secs(mins * 60);
        let eff = rest::step(&mut rest_state, RestEvent::Woke { now: later });
        assert!(eff.is_empty());
        assert_eq!(rest_state.deadline(), None);
    }
    assert_eq!(trims, 1);
}

#[test]
fn env_override_and_app_builder_opt_out_toggle_trim_enabled() {
    assert!(env_allows_trim(None));
    assert!(env_allows_trim(Some("")));
    assert!(env_allows_trim(Some("1")));
    assert!(env_allows_trim(Some("true")));
    assert!(!env_allows_trim(Some("0")));
    assert!(!env_allows_trim(Some(" 0 ")));
    assert!(!env_allows_trim(Some("false")));
    assert!(!env_allows_trim(Some("OFF")));
    assert!(!env_allows_trim(Some("no")));

    let _guard = OPT_OUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let spec = crate::AppSpec::new("TrimOptOut", (320.0, 200.0), || (), |_, _| crate::el());
    let _app = crate::App::new(spec).trim_heap_at_rest(false);
    assert!(!trim_enabled());

    let spec2 = crate::AppSpec::new("TrimOptIn", (320.0, 200.0), || (), |_, _| crate::el());
    let _app2 = crate::App::new(spec2).trim_heap_at_rest(true);
    assert!(trim_enabled());
    set_trim_enabled(true);

    assert!(!trim_c_heap_enabled());
    let spec3 = crate::AppSpec::new("TrimCHeapOn", (320.0, 200.0), || (), |_, _| crate::el());
    let _app3 = crate::App::new(spec3).trim_c_heap_at_rest(true);
    assert!(trim_c_heap_enabled());
    let spec4 = crate::AppSpec::new("TrimCHeapOff", (320.0, 200.0), || (), |_, _| crate::el());
    let _app4 = crate::App::new(spec4).trim_c_heap_at_rest(false);
    assert!(!trim_c_heap_enabled());
    set_trim_c_heap(false);
}

#[test]
fn allocator_probe_detects_glibc_rejects_foreign_allocators_and_handles_concurrent_free_and_wrap() {
    let mut backing = vec![0u8; PROBE_SIZE + 64];
    let used = Cell::new(1024usize);

    // 1. Glibc-backed allocator: used rises by PROBE_SIZE on alloc and drops on dealloc.
    let ptr = backing.as_mut_ptr();
    assert!(probe_glibc_used(
        usize::MAX,
        || used.get(),
        |l| {
            used.set(used.get() + l.size() + 16);
            ptr
        },
        |_, l| {
            used.set(used.get() - (l.size() + 16));
        },
    ));

    // 2. Foreign / custom / LD_PRELOAD allocator: glibc used bytes never move -> false.
    let foreign_used = Cell::new(4096usize);
    assert!(!probe_glibc_used(
        usize::MAX,
        || foreign_used.get(),
        |_| ptr,
        |_, _| {},
    ));

    // 3. Concurrent C free spoils attempt 1, attempt 2 succeeds.
    let attempt = Cell::new(0usize);
    let noisy_used = Cell::new(200_000usize);
    assert!(probe_glibc_used(
        usize::MAX,
        || noisy_used.get(),
        |l| {
            let n = attempt.get();
            attempt.set(n + 1);
            if n == 0 {
                // Concurrent free larger than PROBE_SIZE hides the growth on attempt 1.
                noisy_used.set(noisy_used.get() - 65_536);
            } else {
                noisy_used.set(noisy_used.get() + l.size() + 16);
            }
            ptr
        },
        |_, l| {
            noisy_used.set(noisy_used.get().saturating_sub(l.size() + 16));
        },
    ));

    // 4. Legacy 32-bit mallinfo wrap across u32::MAX boundary still detects exact delta.
    let wrap_used = Cell::new((u32::MAX as usize) - 1024);
    assert!(probe_glibc_used(
        u32::MAX as usize,
        || wrap_used.get(),
        |l| {
            wrap_used.set(wrap_used.get().wrapping_add(l.size() + 16) & (u32::MAX as usize));
            ptr
        },
        |_, l| {
            wrap_used.set(wrap_used.get().wrapping_sub(l.size() + 16) & (u32::MAX as usize));
        },
    ));
}

#[test]
fn allocator_probe_handles_cross_channel_cancellation_partial_noise_and_foreign_spikes() {
    const MMAP_TEST_SIZE: usize = 64 * 1024;
    const LOW_MEM_TEST_SIZE: usize = 48 * 1024;
    const BIG_DROP: usize = 8 * 1024 * 1024;

    let mut backing = vec![0u8; MMAP_TEST_SIZE + 64];
    let ptr = backing.as_mut_ptr();
    let no_sleep = |_: usize, _: bool| {};

    // 1. Cross-channel cancellation: another thread drops 8 MiB from `arena_used` (`uordblks`)
    //    on every attempt while our probe enters `mmap_used` (`hblkhd`). Summing both counters
    //    would hide the probe, but checking channels separately confirms glibc immediately.
    let sample = Cell::new(HeapSample { arena_used: 256 * 1024 * 1024, mmap_used: 1024 * 1024 });
    let outcome = probe_glibc_samples(
        MMAP_TEST_SIZE,
        MMAP_TEST_SIZE / 2,
        usize::MAX,
        &|| sample.get(),
        &|l| {
            let s = sample.get();
            sample.set(HeapSample {
                arena_used: s.arena_used - BIG_DROP,
                mmap_used: s.mmap_used + l.size() + 4096,
            });
            ptr
        },
        &|_, l| {
            let s = sample.get();
            sample.set(HeapSample {
                arena_used: s.arena_used + BIG_DROP,
                mmap_used: s.mmap_used - (l.size() + 4096),
            });
        },
        &no_sleep,
    );
    assert_eq!(outcome, ProbeOutcome::Confirmed);

    // 2. Reverse cross-channel cancellation: concurrent `mmap_used` frees do not mask an
    //    `arena_used` 32 KiB probe.
    let rev = Cell::new(HeapSample { arena_used: 1024 * 1024, mmap_used: 256 * 1024 * 1024 });
    let rev_outcome = probe_glibc_samples(
        PROBE_SIZE,
        PROBE_SIZE,
        usize::MAX,
        &|| rev.get(),
        &|l| {
            let s = rev.get();
            rev.set(HeapSample {
                arena_used: s.arena_used + l.size() + 16,
                mmap_used: s.mmap_used - BIG_DROP,
            });
            ptr
        },
        &|_, l| {
            let s = rev.get();
            rev.set(HeapSample {
                arena_used: s.arena_used - (l.size() + 16),
                mmap_used: s.mmap_used + BIG_DROP,
            });
        },
        &no_sleep,
    );
    assert_eq!(rev_outcome, ProbeOutcome::Confirmed);

    // 3. Partial same-channel concurrent free (size / 4 freed during alloc, size / 4 allocated
    //    during dealloc) on every attempt: exact `min_delta == size` is masked (Inconclusive),
    //    while `min_delta == size / 2` still confirms glibc deterministically.
    let run_partial = |min_delta| {
        let state = Cell::new(HeapSample { arena_used: 0, mmap_used: 64 * 1024 * 1024 });
        probe_glibc_samples(
            MMAP_TEST_SIZE,
            min_delta,
            usize::MAX,
            &|| state.get(),
            &|l| {
                let s = state.get();
                state.set(HeapSample {
                    arena_used: s.arena_used,
                    mmap_used: s.mmap_used + l.size() - l.size() / 4,
                });
                ptr
            },
            &|_, l| {
                let s = state.get();
                state.set(HeapSample {
                    arena_used: s.arena_used,
                    mmap_used: s.mmap_used - (l.size() - l.size() / 4),
                });
            },
            &no_sleep,
        )
    };
    assert_eq!(run_partial(MMAP_TEST_SIZE), ProbeOutcome::Inconclusive);
    assert_eq!(run_partial(MMAP_TEST_SIZE / 2), ProbeOutcome::Confirmed);

    // 4. Foreign allocator with a single coincidental C-library spike must NOT confirm glibc.
    let spike_attempt = Cell::new(0usize);
    let spike_state = Cell::new(HeapSample { arena_used: 4096, mmap_used: 0 });
    let spike_outcome = probe_glibc_samples(
        PROBE_SIZE,
        PROBE_SIZE,
        usize::MAX,
        &|| spike_state.get(),
        &|l| {
            let n = spike_attempt.get();
            spike_attempt.set(n + 1);
            if n == 0 {
                spike_state.set(HeapSample { arena_used: 4096 + l.size() + 16, mmap_used: 0 });
            }
            ptr
        },
        &|_, _| {
            spike_state.set(HeapSample { arena_used: 4096, mmap_used: 0 });
        },
        &no_sleep,
    );
    assert_eq!(spike_outcome, ProbeOutcome::Inconclusive);

    // 5. Foreign allocator with continuous unmatched C-library noise reports Inconclusive
    //    (never false-positive Confirmed, and does not permanently poison the cache).
    let tick = Cell::new(0usize);
    let noisy_foreign = probe_glibc_samples(
        MMAP_TEST_SIZE,
        MMAP_TEST_SIZE / 2,
        usize::MAX,
        &|| {
            let t = tick.get();
            tick.set(t + 1);
            HeapSample { arena_used: 10_000 + t * 128, mmap_used: 0 }
        },
        &|_| ptr,
        &|_, _| {},
        &no_sleep,
    );
    assert_eq!(noisy_foreign, ProbeOutcome::Inconclusive);

    // 6. Quiet foreign allocator exits early after two zero-movement attempts as NotGlibc.
    let quiet_calls = Cell::new(0usize);
    let quiet_foreign = probe_glibc_samples(
        PROBE_SIZE,
        PROBE_SIZE,
        usize::MAX,
        &|| HeapSample { arena_used: 4096, mmap_used: 8192 },
        &|_| {
            quiet_calls.set(quiet_calls.get() + 1);
            ptr
        },
        &|_, _| {},
        &no_sleep,
    );
    assert_eq!(quiet_foreign, ProbeOutcome::NotGlibc);
    assert_eq!(quiet_calls.get(), 2);

    // 7. Tier escalation: noisy primary falls through to large mmap tier (and to low-mem tier
    //    only when the large mmap allocation returns null).
    let sizes = ProbeSizes {
        primary: PROBE_SIZE,
        mmap: MMAP_TEST_SIZE,
        low_mem: Some(LOW_MEM_TEST_SIZE),
    };
    let tier_state = Cell::new(HeapSample { arena_used: 64 * 1024 * 1024, mmap_used: 64 * 1024 * 1024 });
    let escalated = probe_glibc_tiers(
        sizes,
        usize::MAX,
        &|| tier_state.get(),
        &|l| {
            let s = tier_state.get();
            if l.size() == PROBE_SIZE {
                // Concurrent free hides the 32 KiB arena probe on every attempt.
                tier_state.set(HeapSample { arena_used: s.arena_used - 4096, mmap_used: s.mmap_used });
                ptr
            } else if l.size() == MMAP_TEST_SIZE {
                // Simulate tight RLIMIT_AS refusing the large mmap tier.
                std::ptr::null_mut()
            } else {
                // Low-mem fallback lands in `mmap_used` with partial concurrent noise.
                tier_state.set(HeapSample {
                    arena_used: s.arena_used - BIG_DROP,
                    mmap_used: s.mmap_used + l.size() - l.size() / 4,
                });
                ptr
            }
        },
        &|_, l| {
            let s = tier_state.get();
            if l.size() == LOW_MEM_TEST_SIZE {
                tier_state.set(HeapSample {
                    arena_used: s.arena_used + BIG_DROP,
                    mmap_used: s.mmap_used - (l.size() - l.size() / 4),
                });
            }
        },
        &no_sleep,
    );
    assert_eq!(escalated, ProbeOutcome::Confirmed);

    // Quiet primary + quiet mmap returns NotGlibc; quiet primary + all fallbacks OOM also returns NotGlibc.
    let quiet_tiers = probe_glibc_tiers(
        sizes,
        usize::MAX,
        &|| HeapSample { arena_used: 128, mmap_used: 256 },
        &|l| if l.size() == PROBE_SIZE { ptr } else { std::ptr::null_mut() },
        &|_, _| {},
        &no_sleep,
    );
    assert_eq!(quiet_tiers, ProbeOutcome::NotGlibc);
}

#[test]
fn probe_cache_retries_after_inconclusive_noise_and_caches_definitive_outcomes() {
    let mut cache: ProbeCache<u32> = ProbeCache::Unknown;
    let calls = Cell::new(0usize);

    // Noisy inconclusive and alloc-failed probes must not permanently poison the cache.
    assert_eq!(
        cache.resolve(|| {
            calls.set(calls.get() + 1);
            Some((ProbeOutcome::Inconclusive, 7))
        }),
        None
    );
    assert_eq!(cache, ProbeCache::Unknown);
    assert_eq!(
        cache.resolve(|| {
            calls.set(calls.get() + 1);
            Some((ProbeOutcome::AllocFailed, 7))
        }),
        None
    );
    assert_eq!(cache, ProbeCache::Unknown);

    // A later quiet probe confirms glibc and caches permanently without re-probing.
    assert_eq!(
        cache.resolve(|| {
            calls.set(calls.get() + 1);
            Some((ProbeOutcome::Confirmed, 42))
        }),
        Some(42)
    );
    assert_eq!(cache, ProbeCache::Glibc(42));
    assert_eq!(calls.get(), 3);
    assert_eq!(
        cache.resolve(|| {
            calls.set(calls.get() + 1);
            Some((ProbeOutcome::NotGlibc, 0))
        }),
        Some(42)
    );
    assert_eq!(calls.get(), 3);

    // Definitive NotGlibc (quiet mismatch) caches permanently without re-probing.
    let mut foreign: ProbeCache<u32> = ProbeCache::Unknown;
    let foreign_calls = Cell::new(0usize);
    assert_eq!(
        foreign.resolve(|| {
            foreign_calls.set(foreign_calls.get() + 1);
            Some((ProbeOutcome::NotGlibc, 7))
        }),
        None
    );
    assert_eq!(foreign, ProbeCache::NotGlibc);
    assert_eq!(
        foreign.resolve(|| {
            foreign_calls.set(foreign_calls.get() + 1);
            Some((ProbeOutcome::Confirmed, 7))
        }),
        None
    );
    assert_eq!(foreign_calls.get(), 1);

    // Missing glibc symbol (`None`) also caches NotGlibc permanently.
    let mut missing: ProbeCache<u32> = ProbeCache::Unknown;
    assert_eq!(missing.resolve(|| None), None);
    assert_eq!(missing, ProbeCache::NotGlibc);
}

#[test]
fn platform_guard_matches_target_abi_and_coalesces_live_trim() {
    let _guard = OPT_OUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_trim_enabled(true);
    set_trim_c_heap(false);

    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        assert!(!uses_glibc_allocator());
        maybe_trim_heap();
        assert_eq!(test_support::trim_calls(), 0);
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        assert!(
            uses_glibc_allocator(),
            "default Linux/glibc unit test binary should detect glibc allocator"
        );
        test_support::wait_idle();
        test_support::reset_cooldown();
        let before = test_support::trim_calls();

        // Trigger two rests back-to-back: must coalesce into a single background trim.
        maybe_trim_heap();
        maybe_trim_heap();
        test_support::wait_idle();
        let after_first = test_support::trim_calls();
        assert_eq!(after_first, before + 1);

        // Another rest immediately inside the 30 s cooldown must be skipped.
        maybe_trim_heap();
        test_support::wait_idle();
        assert_eq!(test_support::trim_calls(), after_first);

        // Opting out prevents trimming even after resetting cooldown.
        set_trim_enabled(false);
        test_support::reset_cooldown();
        maybe_trim_heap();
        test_support::wait_idle();
        assert_eq!(test_support::trim_calls(), after_first);
        set_trim_enabled(true);
    }
}

#[test]
fn post_compile_trim_state_is_one_shot_and_retries_only_on_spawn_failure() {
    let mut state = PostCompileTrim::default();
    assert_eq!(state, PostCompileTrim::Pending);

    // First attempt transitions Pending -> Running; concurrent attempts coalesce.
    assert!(state.try_start());
    assert_eq!(state, PostCompileTrim::Running);
    assert!(!state.try_start());

    // Failed spawn returns Running -> Pending so a later compile may retry.
    state.finish(false);
    assert_eq!(state, PostCompileTrim::Pending);
    assert!(state.try_start());

    // Successful run transitions Running -> Done permanently.
    state.finish(true);
    assert_eq!(state, PostCompileTrim::Done);
    assert!(!state.try_start());
    state.finish(false);
    assert_eq!(state, PostCompileTrim::Done);

    // Off Linux/glibc, glibc `trim_calls()` stays 0 (`OPT_OUT_LOCK` serializes macOS relief tests).
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        let _guard = OPT_OUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        maybe_trim_heap_post_compile();
        test_support::wait_idle();
        assert_eq!(test_support::trim_calls(), 0);
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let _guard = OPT_OUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_trim_enabled(false);
        maybe_trim_heap_post_compile();
        set_trim_enabled(true);
    }
}

#[test]
fn macos_pressure_relief_coalesces_respects_cooldown_quiet_window_and_opt_out() {
    let t0 = crate::time::now();
    assert!(quiet_window_elapsed(t0, None, MACOS_QUIET_MIN_GAP));
    assert!(!quiet_window_elapsed(
        t0 + MACOS_QUIET_MIN_GAP - Duration::from_millis(1),
        Some(t0),
        MACOS_QUIET_MIN_GAP,
    ));
    assert!(quiet_window_elapsed(
        t0 + MACOS_QUIET_MIN_GAP,
        Some(t0),
        MACOS_QUIET_MIN_GAP,
    ));

    let _guard = OPT_OUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_trim_enabled(true);

    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(test_support::macos_relief_calls(), 0);
    }

    #[cfg(target_os = "macos")]
    {
        assert!(!uses_glibc_allocator());
        assert_eq!(test_support::trim_calls(), 0, "glibc trim_calls must stay 0 on macOS");
        test_support::wait_idle();
        test_support::reset_cooldown();
        let before = test_support::macos_relief_calls();

        // Active rendering on another window suppresses process-wide pressure relief.
        super::heap_trim::note_active_frame_at(crate::time::now());
        maybe_trim_heap();
        test_support::wait_idle();
        assert_eq!(
            test_support::macos_relief_calls(),
            before,
            "active frame inside quiet window must suppress pressure relief",
        );

        // Once quiet, concurrent rests coalesce into a single background relief pass.
        test_support::reset_cooldown();
        for _ in 0..4 {
            maybe_trim_heap();
        }
        test_support::wait_idle();
        let after_first = test_support::macos_relief_calls();
        assert_eq!(after_first, before + 1, "single-flight guard must coalesce concurrent rests");

        // Repeat rest inside the 30 s TRIM_MIN_GAP cooldown skips.
        maybe_trim_heap();
        test_support::wait_idle();
        assert_eq!(test_support::macos_relief_calls(), after_first, "30 s cooldown must skip repeat");

        // Opting out via trim_heap_at_rest(false) suppresses macOS pressure relief even after reset.
        set_trim_enabled(false);
        test_support::reset_cooldown();
        maybe_trim_heap();
        test_support::wait_idle();
        assert_eq!(test_support::macos_relief_calls(), after_first);
        set_trim_enabled(true);
    }
}

#[test]
fn startup_post_compile_trim_does_not_poison_first_rest_after_cooldown() {
    let t0 = crate::time::now();
    let mut post_compile = PostCompileTrim::default();
    let mut trim_state = TrimState::default();
    let mut rest_state = Rest::default();

    // A one-shot post-compile trim completes at t0 + 15 ms, leaving TrimState untouched while
    // still preventing concurrent rest overlap while in flight.
    let mut gate = MacosCoordinatorState::default();
    assert!(post_compile.try_start());
    assert!(gate.try_admit(true, t0 + Duration::from_millis(15)));
    assert!(gate.is_busy());
    assert!(!gate.try_admit(false, t0 + Duration::from_millis(20)), "in-flight post-compile blocks overlap");
    gate.finish(true, t0 + Duration::from_millis(25));
    post_compile.finish(true);
    assert_eq!(post_compile, PostCompileTrim::Done);
    assert!(!gate.is_busy());
    assert_eq!(gate.trim, TrimState::Idle { last_done: None });

    // Window draws at t0 and rests at t0 + REST_AFTER (2 s << TRIM_MIN_GAP = 30 s):
    // the first idle rest must still be admitted cleanly.
    assert!(rest::step(&mut rest_state, RestEvent::Drew { now: t0, low: false }).is_empty());
    let rest_eff: Vec<_> = rest::step(&mut rest_state, RestEvent::Woke { now: t0 + REST_AFTER })
        .into_iter()
        .collect();
    assert_eq!(rest_eff, vec![RestEffect::GiveBackUnused]);
    assert!(
        gate.try_admit(false, t0 + REST_AFTER),
        "post-compile startup trim must never block the t = REST_AFTER (2 s) idle rest trim",
    );
    assert!(gate.is_busy());
    let rest_done = t0 + REST_AFTER + Duration::from_millis(5);
    gate.finish(false, rest_done);
    assert!(!gate.is_busy());

    // Cooldown rejection inside 30 s must return false WITHOUT setting `in_flight` (preventing
    // any lost wakeup for `wait_idle()`).
    assert!(!gate.try_admit(false, rest_done + Duration::from_secs(1)));
    assert!(!gate.is_busy(), "cooldown rejection must never leave in_flight/busy set");
    assert_eq!(
        step(&mut trim_state, TrimEvent::Rested { now: t0 + REST_AFTER })
            .into_iter()
            .collect::<Vec<_>>(),
        vec![TrimEffect::Trim],
    );

    #[cfg(target_os = "macos")]
    {
        let _guard = OPT_OUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_trim_enabled(true);
        test_support::wait_idle();
        test_support::reset_cooldown();
        super::heap_trim::reset_macos_post_compile_for_test();
        let before = test_support::macos_relief_calls();

        maybe_trim_heap_post_compile();
        test_support::wait_idle();
        let after_post = test_support::macos_relief_calls();
        assert_eq!(after_post, before + 1, "post-compile relief runs once");

        // Immediately resting without resetting the 30 s cooldown must still run relief.
        maybe_trim_heap();
        test_support::wait_idle();
        assert_eq!(
            test_support::macos_relief_calls(),
            after_post + 1,
            "macOS post-compile relief must not poison TrimState's 30 s rest cooldown",
        );

        // Racing `wait_idle()` against cooldown-rejected `maybe_trim_heap()` calls must never
        // block or lose a wakeup.
        let calls_before_reject = test_support::macos_relief_calls();
        let waiter = std::thread::spawn(|| {
            for _ in 0..64 {
                test_support::wait_idle();
            }
        });
        for _ in 0..64 {
            maybe_trim_heap();
        }
        waiter.join().expect("wait_idle must never block on cooldown-rejected rests");
        assert_eq!(
            test_support::macos_relief_calls(),
            calls_before_reject,
            "cooldown-rejected calls must not trigger extra relief passes",
        );
    }
}
