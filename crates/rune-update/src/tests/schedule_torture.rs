//! Torture suite for `AutoCheckState` and `StageBackoff`: `1,000` seeded 30-day virtual
//! monotonic-clock storms asserting invariants `I-S1`..`I-S4`.

#![forbid(unsafe_code)]

use std::time::Duration;

use crate::model::BuildChannel;
use crate::schedule::{
    ACTIVE_GRACE, AutoCheckEffect, AutoCheckEvent, AutoCheckState, BACKOFF_FIRST, BACKOFF_SECOND,
    FocusWindow, READY_REFRESH_DEV, READY_REFRESH_RELEASE, StageBackoff, ready_refresh_interval,
};
use crate::tests::rng::{SplitMix64, fuzz_iters, fuzz_seed};

#[cfg(feature = "in-app")]
fn test_clock_base() -> crate::time::Instant {
    rune_core::time::now()
}

#[cfg(not(feature = "in-app"))]
#[allow(clippy::disallowed_methods)]
fn test_clock_base() -> crate::time::Instant {
    std::time::Instant::now()
}

#[test]
fn schedule_exact_boundary_invariants_is1_to_is4() {
    let base = test_clock_base();
    let t = |secs: u64| base + Duration::from_secs(secs);

    // I-S1: Channel cooldown durations.
    assert_eq!(ready_refresh_interval(BuildChannel::Dev), READY_REFRESH_DEV);
    assert_eq!(
        ready_refresh_interval(BuildChannel::Beta),
        READY_REFRESH_RELEASE
    );
    assert_eq!(
        ready_refresh_interval(BuildChannel::Stable),
        READY_REFRESH_RELEASE
    );
    assert_eq!(
        ready_refresh_interval(BuildChannel::Local),
        READY_REFRESH_RELEASE
    );
    assert_eq!(
        ready_refresh_interval(BuildChannel::Other),
        READY_REFRESH_RELEASE
    );
    assert_eq!(READY_REFRESH_DEV, Duration::from_secs(6 * 3600));
    assert_eq!(READY_REFRESH_RELEASE, Duration::from_secs(3600));
    assert_eq!(ACTIVE_GRACE, Duration::from_secs(1800));

    // Exact 6h boundary on Dev.
    let mut st = AutoCheckState::default();
    assert_eq!(
        st.step(AutoCheckEvent::EnteredReady { now: t(100) }),
        AutoCheckEffect::None
    );
    assert_eq!(
        st.step(AutoCheckEvent::Tick {
            now: t(100 + 6 * 3600 - 1),
            ready_refresh: READY_REFRESH_DEV
        }),
        AutoCheckEffect::None
    );
    assert_eq!(
        st.step(AutoCheckEvent::Tick {
            now: t(100 + 6 * 3600),
            ready_refresh: READY_REFRESH_DEV
        }),
        AutoCheckEffect::CheckNow
    );
    // Re-armed for another full 6h immediately.
    assert_eq!(
        st.step(AutoCheckEvent::Tick {
            now: t(100 + 12 * 3600 - 1),
            ready_refresh: READY_REFRESH_DEV,
        }),
        AutoCheckEffect::None
    );

    // I-S2 & I-S3: Exact 1,800s unfocused cutoff + immediate refocus wake.
    let mut st2 = AutoCheckState::default();
    assert!(!st2.needs_focus_update(true));
    assert!(st2.needs_focus_update(false));
    assert_eq!(
        st2.step(AutoCheckEvent::FocusChanged {
            focused: false,
            now: t(10)
        }),
        AutoCheckEffect::None
    );
    assert!(!st2.needs_focus_update(false));
    assert!(st2.needs_focus_update(true));
    // 1799s unfocused: still active -> CheckNow.
    assert_eq!(
        st2.step(AutoCheckEvent::Tick {
            now: t(10 + 1799),
            ready_refresh: READY_REFRESH_RELEASE
        }),
        AutoCheckEffect::CheckNow
    );
    // 1800s unfocused: transitions to DeferredUntilFocus -> None.
    assert_eq!(
        st2.step(AutoCheckEvent::Tick {
            now: t(10 + 1800),
            ready_refresh: READY_REFRESH_RELEASE
        }),
        AutoCheckEffect::None
    );
    assert_eq!(st2, AutoCheckState::DeferredUntilFocus);
    assert!(!st2.needs_focus_update(false));
    assert!(st2.needs_focus_update(true));
    // Refocus wakes immediately!
    assert_eq!(
        st2.step(AutoCheckEvent::FocusChanged {
            focused: true,
            now: t(5000)
        }),
        AutoCheckEffect::CheckNow
    );
    assert_eq!(
        st2,
        AutoCheckState::Active {
            focus: FocusWindow::Focused
        }
    );

    // I-S4: StageBackoff 1h -> 4h -> stop ladder, version isolation, manual reset.
    let mut bo = StageBackoff::default();
    assert_eq!(bo.blocks("2.0.0", t(0)), None);
    bo.record_failure("2.0.0".into(), "disk full".into(), t(1000));
    assert_eq!(bo.failures(), 1);
    assert_eq!(bo.retry_at(), Some(t(1000) + BACKOFF_FIRST));
    assert_eq!(bo.blocks("2.0.0", t(1000 + 3599)), Some("disk full"));
    assert_eq!(bo.blocks("2.0.0", t(1000 + 3600)), None);
    assert_eq!(bo.blocks("2.0.1", t(1000 + 10)), None); // version isolation

    bo.record_failure("2.0.0".into(), "sha mismatch".into(), t(5000));
    assert_eq!(bo.failures(), 2);
    assert_eq!(bo.retry_at(), Some(t(5000) + BACKOFF_SECOND));
    assert_eq!(
        bo.blocks("2.0.0", t(5000 + 4 * 3600 - 1)),
        Some("sha mismatch")
    );
    assert_eq!(bo.blocks("2.0.0", t(5000 + 4 * 3600)), None);

    bo.record_failure("2.0.0".into(), "perm".into(), t(20_000));
    assert_eq!(bo.failures(), 3);
    assert_eq!(bo.retry_at(), None);
    // Saturated indefinitely (even 30 days later).
    assert_eq!(bo.blocks("2.0.0", t(20_000 + 30 * 86_400)), Some("perm"));

    // Newer version resets ladder to 1.
    bo.record_failure("2.0.1".into(), "net".into(), t(30_000));
    assert_eq!(bo.failures(), 1);
    assert_eq!(bo.failed_version(), Some("2.0.1"));
    assert_eq!(bo.blocks("2.0.0", t(30_001)), None);
    assert_eq!(bo.blocks("2.0.1", t(30_001)), Some("net"));

    // Manual reset clears immediately.
    bo.reset();
    assert_eq!(bo.failures(), 0);
    assert_eq!(bo.blocks("2.0.1", t(30_002)), None);
}

#[test]
fn schedule_1000_seeded_30_day_virtual_clock_storms() {
    let seed = fuzz_seed(0x5255_4e45_0002_b102);
    let iters = fuzz_iters(1_000);
    let mut rng = SplitMix64::new(seed);
    let base = test_clock_base();
    const THIRTY_DAYS_SECS: u64 = 30 * 24 * 60 * 60;

    for storm in 0..iters {
        let channel = match rng.next_usize(4) {
            0 => BuildChannel::Dev,
            1 => BuildChannel::Beta,
            2 => BuildChannel::Stable,
            _ => BuildChannel::Local,
        };
        let ready_refresh = ready_refresh_interval(channel);
        let mut st = AutoCheckState::default();
        let mut bo = StageBackoff::default();
        let mut elapsed_secs: u64 = 0;

        // Shadow reference state to verify I-S1..I-S4 at every single transition.
        let mut shadow_focused = true;
        let mut shadow_unfocused_since: Option<u64> = None;
        let mut shadow_ready_at: Option<u64> = None;
        let mut shadow_deferred = false;

        while elapsed_secs < THIRTY_DAYS_SECS {
            // Advance virtual clock between 1 second and 3 hours.
            let step = match rng.next_usize(5) {
                0 => 1 + (rng.next_u64() % 60),
                1 => 60 + (rng.next_u64() % 1800),
                2 => 1800,
                3 => 3600,
                _ => 60 + (rng.next_u64() % (3 * 3600)),
            };
            elapsed_secs = elapsed_secs.saturating_add(step);
            let now = base + Duration::from_secs(elapsed_secs);

            // Verify `needs_focus_update` soundness on EVERY step: if it returns false,
            // feeding FocusChanged must NOT mutate state or emit CheckNow!
            for probe_focus in [false, true] {
                if !st.needs_focus_update(probe_focus) {
                    let mut copy = st;
                    let eff = copy.step(AutoCheckEvent::FocusChanged {
                        focused: probe_focus,
                        now,
                    });
                    assert_eq!(
                        (copy, eff),
                        (st, AutoCheckEffect::None),
                        "I-S3 needs_focus_update({probe_focus}) lied in storm {storm} at t={elapsed_secs}"
                    );
                }
            }

            match rng.next_usize(6) {
                0..=2 => {
                    // Tick
                    let eff = st.step(AutoCheckEvent::Tick { now, ready_refresh });
                    let inactive = !shadow_focused
                        && shadow_unfocused_since.is_some_and(|since| {
                            elapsed_secs.saturating_sub(since) >= ACTIVE_GRACE.as_secs()
                        });
                    let expected = if shadow_deferred {
                        AutoCheckEffect::None
                    } else if let Some(staged_at) = shadow_ready_at {
                        if elapsed_secs.saturating_sub(staged_at) < ready_refresh.as_secs() {
                            AutoCheckEffect::None
                        } else if inactive {
                            shadow_deferred = true;
                            shadow_ready_at = None;
                            AutoCheckEffect::None
                        } else {
                            shadow_ready_at = Some(elapsed_secs);
                            AutoCheckEffect::CheckNow
                        }
                    } else if inactive {
                        shadow_deferred = true;
                        AutoCheckEffect::None
                    } else {
                        AutoCheckEffect::CheckNow
                    };
                    assert_eq!(
                        eff, expected,
                        "I-S1/I-S2 tick mismatch in storm {storm} ({channel:?}) at t={elapsed_secs}"
                    );
                }
                3 => {
                    // FocusChanged
                    let focused = rng.next_bool();
                    let eff = st.step(AutoCheckEvent::FocusChanged { focused, now });
                    let expected = if shadow_deferred && focused {
                        shadow_deferred = false;
                        shadow_focused = true;
                        shadow_unfocused_since = None;
                        AutoCheckEffect::CheckNow
                    } else {
                        if focused {
                            shadow_focused = true;
                            shadow_unfocused_since = None;
                        } else if shadow_focused {
                            shadow_focused = false;
                            shadow_unfocused_since = Some(elapsed_secs);
                        }
                        AutoCheckEffect::None
                    };
                    assert_eq!(
                        eff, expected,
                        "I-S3 focus mismatch in storm {storm} at t={elapsed_secs}"
                    );
                }
                4 => {
                    // EnteredReady
                    let eff = st.step(AutoCheckEvent::EnteredReady { now });
                    assert_eq!(eff, AutoCheckEffect::None);
                    if shadow_deferred {
                        shadow_deferred = false;
                        shadow_focused = false;
                        shadow_unfocused_since = Some(elapsed_secs);
                    }
                    shadow_ready_at = Some(elapsed_secs);
                }
                _ => {
                    // LeftReady + StageBackoff exercise
                    let eff = st.step(AutoCheckEvent::LeftReady);
                    assert_eq!(eff, AutoCheckEffect::None);
                    shadow_ready_at = None;

                    let ver = if rng.next_bool() { "2.1.0" } else { "2.2.0" };
                    match rng.next_usize(4) {
                        0 => bo.record_failure(ver.into(), "fail".into(), now),
                        1 => bo.reset(),
                        _ => {
                            let blocked = bo.blocks(ver, now).is_some();
                            if bo.failed_version() != Some(ver) {
                                assert!(!blocked, "I-S4 cross-version leak");
                            } else if bo.failures() >= 3 {
                                assert!(blocked, "I-S4 saturated backoff stopped blocking");
                            }
                        }
                    }
                }
            }
        }
    }
}
