use std::time::Duration;

use super::{
    MinimizedGpu, MinimizedGpuEffect, MinimizedGpuEvent, can_release_minimized_gpu,
    is_minimized_for_gpu_release, should_evict_gpu_pool, step,
};
use crate::gpu::fallback::GpuMode;
use crate::machine::{Attempt, Effects, Seq};

#[test]
fn minimize_deadline_wake_release_restore_reattach_cycle() {
    let mut seq = Seq::new();
    let mut state = MinimizedGpu::default();
    let t0 = crate::time::now();
    let after = Duration::from_secs(30);

    assert_eq!(state, MinimizedGpu::Kept);
    assert_eq!(state.deadline(), None);
    assert!(!state.is_released());
    assert_eq!(state.released_mode(), None);

    // Minimize arms Waiting with a fresh Attempt and due = t0 + after.
    let eff = step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now: t0, after });
    assert_eq!(eff, Effects::none());
    let (attempt, due) = state.waiting().expect("must enter Waiting");
    assert_eq!(attempt, Attempt(1));
    assert_eq!(due, t0 + after);
    assert_eq!(state.deadline(), Some(t0 + after));

    // Duplicate Minimized while Waiting keeps the original attempt and deadline.
    let eff = step(
        &mut seq,
        &mut state,
        MinimizedGpuEvent::Minimized { now: t0 + Duration::from_secs(5), after },
    );
    assert_eq!(eff, Effects::none());
    assert_eq!(state, MinimizedGpu::Waiting { attempt: Attempt(1), due: t0 + after });

    // Early wake before due does nothing.
    let eff = step(
        &mut seq,
        &mut state,
        MinimizedGpuEvent::Woke {
            attempt: Attempt(1),
            now: t0 + Duration::from_secs(29),
            mode: GpuMode::Hardware,
        },
    );
    assert_eq!(eff, Effects::none());
    assert_eq!(state, MinimizedGpu::Waiting { attempt: Attempt(1), due: t0 + after });

    // Wake at due transitions Waiting -> Released { Hardware } and emits Release.
    let eff = step(
        &mut seq,
        &mut state,
        MinimizedGpuEvent::Woke {
            attempt: Attempt(1),
            now: t0 + after,
            mode: GpuMode::Hardware,
        },
    );
    assert_eq!(eff, Effects::one(MinimizedGpuEffect::Release));
    assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Hardware });
    assert!(state.is_released());
    assert_eq!(state.released_mode(), Some(GpuMode::Hardware));
    assert_eq!(state.deadline(), None);

    // Extra Minimized or Woke while Released is a no-op.
    assert_eq!(
        step(
            &mut seq,
            &mut state,
            MinimizedGpuEvent::Minimized { now: t0 + after + Duration::from_secs(1), after },
        ),
        Effects::none()
    );
    assert_eq!(
        step(
            &mut seq,
            &mut state,
            MinimizedGpuEvent::Woke {
                attempt: Attempt(1),
                now: t0 + after + Duration::from_secs(2),
                mode: GpuMode::Software,
            },
        ),
        Effects::none()
    );
    assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Hardware });

    // Restore while Released emits Reattach(mode) and stays Released until Reattached confirms.
    let eff = step(&mut seq, &mut state, MinimizedGpuEvent::Restored);
    assert_eq!(eff, Effects::one(MinimizedGpuEffect::Reattach(GpuMode::Hardware)));
    assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Hardware });

    // If first restore was suspended at 0x0, a second Restored retries cleanly.
    let eff = step(&mut seq, &mut state, MinimizedGpuEvent::Restored);
    assert_eq!(eff, Effects::one(MinimizedGpuEffect::Reattach(GpuMode::Hardware)));
    assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Hardware });

    // Reattached returns the state machine to Kept.
    let eff = step(&mut seq, &mut state, MinimizedGpuEvent::Reattached);
    assert_eq!(eff, Effects::none());
    assert_eq!(state, MinimizedGpu::Kept);
}

#[test]
fn early_restore_cancels_waiting_and_rejects_stale_attempt() {
    let mut seq = Seq::new();
    let mut state = MinimizedGpu::default();
    let t0 = crate::time::now();
    let after = Duration::from_secs(10);

    step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now: t0, after });
    let (first_attempt, _) = state.waiting().expect("waiting on first minimize");
    assert_eq!(first_attempt, Attempt(1));

    // Restoring before the deadline cancels Waiting with zero side effects.
    let eff = step(&mut seq, &mut state, MinimizedGpuEvent::Restored);
    assert_eq!(eff, Effects::none());
    assert_eq!(state, MinimizedGpu::Kept);

    // Restoring while already Kept is a no-op.
    assert_eq!(step(&mut seq, &mut state, MinimizedGpuEvent::Restored), Effects::none());
    assert_eq!(state, MinimizedGpu::Kept);

    // Re-minimizing gets a fresh Attempt(2).
    let t1 = t0 + Duration::from_secs(15);
    step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now: t1, after });
    let (second_attempt, due2) = state.waiting().expect("waiting on second minimize");
    assert_eq!(second_attempt, Attempt(2));
    assert_eq!(due2, t1 + after);

    // Stale Attempt(1) firing even past due2 must be ignored.
    let eff = step(
        &mut seq,
        &mut state,
        MinimizedGpuEvent::Woke {
            attempt: first_attempt,
            now: due2 + Duration::from_secs(1),
            mode: GpuMode::Hardware,
        },
    );
    assert_eq!(eff, Effects::none());
    assert_eq!(state, MinimizedGpu::Waiting { attempt: second_attempt, due: due2 });

    // Matching Attempt(2) at due2 releases cleanly.
    let eff = step(
        &mut seq,
        &mut state,
        MinimizedGpuEvent::Woke {
            attempt: second_attempt,
            now: due2,
            mode: GpuMode::Software,
        },
    );
    assert_eq!(eff, Effects::one(MinimizedGpuEffect::Release));
    assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Software });

    // Restoring preserves Software mode.
    assert_eq!(
        step(&mut seq, &mut state, MinimizedGpuEvent::Restored),
        Effects::one(MinimizedGpuEffect::Reattach(GpuMode::Software))
    );
}

#[test]
fn repeated_minimize_release_restore_cycles_advance_attempt_monotonically() {
    let mut seq = Seq::new();
    let mut state = MinimizedGpu::default();
    let mut now = crate::time::now();
    let after = Duration::from_secs(5);

    for cycle in 1..=8u32 {
        let mode = if cycle % 2 == 0 { GpuMode::Software } else { GpuMode::Hardware };
        assert_eq!(
            step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now, after }),
            Effects::none()
        );
        let (attempt, due) = state.waiting().expect("waiting");
        assert_eq!(attempt, Attempt(cycle));
        now = due;
        assert_eq!(
            step(&mut seq, &mut state, MinimizedGpuEvent::Woke { attempt, now, mode }),
            Effects::one(MinimizedGpuEffect::Release)
        );
        assert_eq!(state, MinimizedGpu::Released { mode });
        assert_eq!(
            step(&mut seq, &mut state, MinimizedGpuEvent::Restored),
            Effects::one(MinimizedGpuEffect::Reattach(mode))
        );
        assert_eq!(
            step(&mut seq, &mut state, MinimizedGpuEvent::Reattached),
            Effects::none()
        );
        assert_eq!(state, MinimizedGpu::Kept);
        now += Duration::from_secs(1);
    }
}

#[test]
fn zero_delay_and_overflow_delay_handle_boundaries_safely() {
    let mut seq = Seq::new();
    let mut state = MinimizedGpu::default();
    let t0 = crate::time::now();

    // Duration::MAX overflows Instant::checked_add -> safely stays Kept.
    assert_eq!(
        step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now: t0, after: Duration::MAX }),
        Effects::none()
    );
    assert_eq!(state, MinimizedGpu::Kept);

    // Duration::ZERO arms Waiting with due == now so immediate wake releases.
    assert_eq!(
        step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now: t0, after: Duration::ZERO }),
        Effects::none()
    );
    let (attempt, due) = state.waiting().expect("waiting at zero delay");
    assert_eq!(due, t0);
    assert_eq!(
        step(&mut seq, &mut state, MinimizedGpuEvent::Woke { attempt, now: t0, mode: GpuMode::Hardware }),
        Effects::one(MinimizedGpuEffect::Release)
    );
    assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Hardware });
}

#[test]
fn minimized_detection_and_pool_eviction_predicates() {
    // Win32 IsIconic or zero-size inner rect counts as minimized; non-zero visible does not.
    assert!(is_minimized_for_gpu_release(true, (1280, 800)));
    assert!(is_minimized_for_gpu_release(true, (0, 0)));
    assert!(is_minimized_for_gpu_release(false, (0, 0)));
    assert!(is_minimized_for_gpu_release(false, (0, 800)));
    assert!(is_minimized_for_gpu_release(false, (1280, 0)));
    assert!(!is_minimized_for_gpu_release(false, (1280, 800)));

    // Unshared or lost GPU evicts gpu_pool; healthy shared GPU stays pooled for siblings.
    assert!(should_evict_gpu_pool(1, false));
    assert!(should_evict_gpu_pool(0, false));
    assert!(should_evict_gpu_pool(2, true));
    assert!(!should_evict_gpu_pool(2, false));
    assert!(!should_evict_gpu_pool(4, false));

    // Eligibility requires shown, non-finished, Recover (non-terminal), unlatched, non-launcher, healthy GPU.
    assert!(can_release_minimized_gpu(true, false, false, false, false, true));
    assert!(!can_release_minimized_gpu(false, false, false, false, false, true), "hidden refused");
    assert!(!can_release_minimized_gpu(true, true, false, false, false, true), "finished refused");
    assert!(!can_release_minimized_gpu(true, false, true, false, false, true), "Terminal policy refused");
    assert!(!can_release_minimized_gpu(true, false, false, true, false, true), "latched failure refused");
    assert!(!can_release_minimized_gpu(true, false, false, false, true, true), "launcher refused");
    assert!(!can_release_minimized_gpu(true, false, false, false, false, false), "lost or missing GPU refused");
}

#[test]
fn app_and_window_spec_builders_default_none_and_set_duration() {
    let default_app = crate::App::new(crate::AppSpec::new("main", (320.0, 200.0), || (), |_, _| crate::el()));
    assert_eq!(default_app.release_gpu_minimized, None);

    let delay = Duration::from_secs(45);
    let opted_in_app = default_app.release_gpu_when_minimized(delay);
    assert_eq!(opted_in_app.release_gpu_minimized, Some(delay));

    let spec = crate::WindowSpec::new(
        "secondary",
        crate::AppSpec::new("secondary", (320.0, 200.0), || (), |_, _| crate::el()),
    );
    assert_eq!(spec.app.release_gpu_minimized, None);
    let spec = spec.release_gpu_when_minimized(delay);
    assert_eq!(spec.app.release_gpu_minimized, Some(delay));
}
