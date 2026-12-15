use std::time::Duration;

use super::{PRESSED_AFTER, REST_AFTER, Rest, RestEffect, RestEvent, SUSTAINED_TRIM_AFTER, step};

#[test]
fn sustained_animation_emits_periodic_soft_give_back_every_30s() {
    let t0 = crate::time::now();
    let mut state = Rest::default();
    assert!(
        step(
            &mut state,
            RestEvent::Drew {
                now: t0,
                low: false
            }
        )
        .is_empty()
    );

    // Continuous drawing every 1 s keeps resetting the 2 s idle timer, never going Idle.
    let mut trims = Vec::new();
    for sec in 1..=95 {
        let now = t0 + Duration::from_secs(sec);
        let eff: Vec<_> = step(&mut state, RestEvent::Woke { now })
            .into_iter()
            .collect();
        if !eff.is_empty() {
            assert_eq!(
                eff,
                vec![RestEffect::TrimUnused],
                "sustained trim must emit TrimUnused, not GiveBackUnused",
            );
            assert!(
                matches!(state, Rest::Drawing { .. }),
                "soft trim stays Drawing"
            );
            trims.push(sec);
        }
        assert!(step(&mut state, RestEvent::Drew { now, low: false }).is_empty());
    }
    assert_eq!(
        trims,
        vec![30, 60, 90],
        "soft trim fires once every SUSTAINED_TRIM_AFTER"
    );

    // Stopping animation transitions to Idle after REST_AFTER with no periodic idle timer.
    let idle_at = t0 + Duration::from_secs(95) + REST_AFTER;
    assert_eq!(
        step(&mut state, RestEvent::Woke { now: idle_at })
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused],
    );
    assert_eq!(state, Rest::Idle);
    assert_eq!(state.deadline(), None);
    assert!(
        step(
            &mut state,
            RestEvent::Woke {
                now: idle_at + SUSTAINED_TRIM_AFTER * 2
            }
        )
        .is_empty()
    );
}

#[test]
fn unseen_and_sleep_jump_reset_sustained_trim_cleanly() {
    let t0 = crate::time::now();
    let mut state = Rest::default();
    assert!(
        step(
            &mut state,
            RestEvent::Drew {
                now: t0,
                low: false
            }
        )
        .is_empty()
    );
    assert!(
        step(
            &mut state,
            RestEvent::Drew {
                now: t0 + Duration::from_secs(20),
                low: false
            }
        )
        .is_empty()
    );

    // Going unseen drops everything and clears the sustained clock.
    assert_eq!(
        step(&mut state, RestEvent::Unseen)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackAll],
    );
    let resume = t0 + Duration::from_secs(29);
    assert!(
        step(
            &mut state,
            RestEvent::Drew {
                now: resume,
                low: false
            }
        )
        .is_empty()
    );
    assert!(
        step(
            &mut state,
            RestEvent::Woke {
                now: t0 + SUSTAINED_TRIM_AFTER
            }
        )
        .is_empty()
    );

    // Jumping past both due and soft_due transitions directly to Idle with one effect.
    assert_eq!(
        step(
            &mut state,
            RestEvent::Woke {
                now: resume + SUSTAINED_TRIM_AFTER + REST_AFTER
            }
        )
        .into_iter()
        .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused],
    );
    assert_eq!(state, Rest::Idle);
}

#[test]
fn continuous_120hz_drawing_emits_trim_unused_on_interval_and_respects_min_gap() {
    let t0 = crate::time::now();
    let mut state = Rest::default();
    assert!(
        step(
            &mut state,
            RestEvent::Drew {
                now: t0,
                low: false
            }
        )
        .is_empty()
    );

    let frame_step = Duration::from_micros(8_333);
    let total = SUSTAINED_TRIM_AFTER * 3 + Duration::from_secs(5);
    let mut elapsed = Duration::ZERO;
    let mut trim_times = Vec::new();
    while elapsed < total {
        elapsed += frame_step;
        let now = t0 + elapsed;
        let eff: Vec<_> = step(&mut state, RestEvent::Woke { now })
            .into_iter()
            .collect();
        if !eff.is_empty() {
            assert_eq!(eff, vec![RestEffect::TrimUnused]);
            assert!(matches!(state, Rest::Drawing { .. }));
            if let Some(&prev) = trim_times.last() {
                assert!(
                    now.saturating_duration_since(prev) >= SUSTAINED_TRIM_AFTER,
                    "consecutive active trims must respect SUSTAINED_TRIM_AFTER gap",
                );
            }
            trim_times.push(now);
            // Extra sub-frame wakes right after a trim must not re-fire.
            assert!(
                step(
                    &mut state,
                    RestEvent::Woke {
                        now: now + Duration::from_millis(1)
                    }
                )
                .is_empty()
            );
        }
        assert!(step(&mut state, RestEvent::Drew { now, low: false }).is_empty());
    }
    assert_eq!(
        trim_times.len(),
        3,
        "expected 3 soft trims across 95 s at 120 Hz"
    );

    // Stopping animation triggers a single real idle rest and resets the sustained timer.
    let idle_at = t0 + elapsed + REST_AFTER;
    assert_eq!(
        step(&mut state, RestEvent::Woke { now: idle_at })
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused],
    );
    assert_eq!(state, Rest::Idle);
    assert_eq!(state.deadline(), None);

    // Resuming starts a fresh SUSTAINED_TRIM_AFTER window while drawing keeps due sliding.
    let resume = idle_at + Duration::from_secs(10);
    assert!(
        step(
            &mut state,
            RestEvent::Drew {
                now: resume,
                low: false
            }
        )
        .is_empty()
    );
    for sec in 1..30 {
        let t = resume + Duration::from_secs(sec);
        assert!(step(&mut state, RestEvent::Woke { now: t }).is_empty());
        assert!(step(&mut state, RestEvent::Drew { now: t, low: false }).is_empty());
    }
    assert!(
        step(
            &mut state,
            RestEvent::Woke {
                now: resume + SUSTAINED_TRIM_AFTER - Duration::from_millis(1)
            }
        )
        .is_empty()
    );
    assert_eq!(
        step(
            &mut state,
            RestEvent::Woke {
                now: resume + SUSTAINED_TRIM_AFTER
            }
        )
        .into_iter()
        .collect::<Vec<_>>(),
        vec![RestEffect::TrimUnused],
    );
}

#[test]
fn low_memory_continuous_drawing_keeps_sustained_trim_cadence_and_rests_at_pressed_after() {
    let t0 = crate::time::now();
    let mut state = Rest::default();
    assert!(step(&mut state, RestEvent::Drew { now: t0, low: true }).is_empty());

    // Drawing every 200 ms under low-memory pressure keeps pushing the 1 s deadline out
    // without thrashing trims every PRESSED_AFTER.
    let mut trims = 0usize;
    let mut elapsed = Duration::ZERO;
    while elapsed < Duration::from_secs(65) {
        elapsed += Duration::from_millis(200);
        let now = t0 + elapsed;
        let eff: Vec<_> = step(&mut state, RestEvent::Woke { now })
            .into_iter()
            .collect();
        if !eff.is_empty() {
            assert_eq!(eff, vec![RestEffect::TrimUnused]);
            trims += 1;
        }
        assert!(step(&mut state, RestEvent::Drew { now, low: true }).is_empty());
    }
    assert_eq!(
        trims, 2,
        "low memory during sustained drawing still trims every 30 s"
    );

    // Once drawing stops under low memory, idle rest fires at PRESSED_AFTER.
    let last = t0 + elapsed;
    assert_eq!(state.deadline(), Some(last + PRESSED_AFTER));
    assert_eq!(
        step(
            &mut state,
            RestEvent::Woke {
                now: last + PRESSED_AFTER
            }
        )
        .into_iter()
        .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused],
    );
    assert_eq!(state, Rest::Idle);
    assert_eq!(state.deadline(), None);
}

#[test]
fn wake_deadline_suppressed_while_paced_and_restored_when_unpaced_with_sustained_trim() {
    let t0 = crate::time::now();
    let mut state = Rest::default();
    assert_eq!(state.wake_deadline(false, true, t0), None);
    assert_eq!(state.wake_deadline(false, false, t0), None);
    assert_eq!(state.wake_deadline(true, false, t0), None);

    assert!(
        step(
            &mut state,
            RestEvent::Drew {
                now: t0,
                low: false
            }
        )
        .is_empty()
    );
    assert_eq!(
        state.wake_deadline(true, false, t0),
        None,
        "paced window omits sliding rest timer"
    );
    assert_eq!(state.wake_deadline(false, true, t0), Some(t0 + REST_AFTER));
    assert_eq!(state.wake_deadline(false, false, t0), Some(t0 + REST_AFTER));

    // 35 s of 120 Hz paced drawing keeps wake_deadline(true, ..) == None while still firing
    // TrimUnused at SUSTAINED_TRIM_AFTER via active Woke turns.
    let frame_step = Duration::from_micros(8_333);
    let mut elapsed = Duration::ZERO;
    let mut trims = 0usize;
    while elapsed < Duration::from_secs(35) {
        elapsed += frame_step;
        let now = t0 + elapsed;
        let eff: Vec<_> = step(&mut state, RestEvent::Woke { now })
            .into_iter()
            .collect();
        if !eff.is_empty() {
            assert_eq!(eff, vec![RestEffect::TrimUnused]);
            trims += 1;
        }
        assert!(step(&mut state, RestEvent::Drew { now, low: false }).is_empty());
        assert_eq!(state.wake_deadline(true, false, now), None);
    }
    assert_eq!(trims, 1, "sustained TrimUnused still fires while paced");

    // Once pacing stops and the window settles idle, wake_deadline arms the exact idle deadline
    // without adding up to a full extra second of upward quantization.
    let stop = t0 + elapsed;
    let exact_due = state.deadline().expect("drawing deadline");
    let armed = state
        .wake_deadline(false, true, stop)
        .expect("settled idle wake deadline");
    assert_eq!(
        armed, exact_due,
        "settled idle window must wake at exact due"
    );

    // While still active unpaced, wake_deadline remains quantized within [exact_due, exact_due + 1s).
    let active_quantized = state
        .wake_deadline(false, false, stop)
        .expect("unpaced active wake deadline");
    assert!(
        active_quantized >= exact_due,
        "quantized deadline must never fire early"
    );
    assert!(
        active_quantized.saturating_duration_since(exact_due) < Duration::from_secs(1),
        "quantized deadline must stay within 1 s of exact due",
    );

    // Waking at the exact deadline transitions directly to Idle in one wake.
    assert_eq!(
        step(&mut state, RestEvent::Woke { now: armed })
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused],
    );
    assert_eq!(state, Rest::Idle);
    assert_eq!(state.wake_deadline(false, true, armed), None);
    assert_eq!(state.wake_deadline(true, false, armed), None);
}

#[test]
fn settled_idle_wake_deadline_is_unquantized_at_exact_rest_after() {
    let t0 = crate::time::now();
    let mut state = Rest::default();

    // Frame 1 at t0 anchors soft_due at t0 + 30 s; Frame 2 at t0 + 8 ms (e.g. offscreen overscan
    // hydration) slides due to t0 + 2.008 s while soft_due stays at t0 + 30 s.
    assert!(
        step(
            &mut state,
            RestEvent::Drew {
                now: t0,
                low: false
            }
        )
        .is_empty()
    );
    let t1 = t0 + Duration::from_millis(8);
    assert!(
        step(
            &mut state,
            RestEvent::Drew {
                now: t1,
                low: false
            }
        )
        .is_empty()
    );

    // While still actively drawing unpaced, upward 1-second quantization rounds to t0 + 3.000 s.
    assert_eq!(
        state.wake_deadline(false, false, t1),
        Some(t0 + Duration::from_secs(3)),
        "active unpaced window still quantizes to whole-second grid",
    );

    // Once settled idle, the OS timer will not be reprogrammed again: return exact t1 + REST_AFTER
    // (t0 + 2.008 s), never delaying GiveBackUnused upward to t0 + 3.000 s.
    assert_eq!(
        state.wake_deadline(false, true, t1),
        Some(t1 + REST_AFTER),
        "settled idle window must wake at t_draw + REST_AFTER, not +3.0 s",
    );

    // Verify exact unquantized deadlines across sub-second offsets and past soft_due.
    for offset_ms in [1u64, 16, 250, 500, 999, 29_016] {
        let now = t0 + Duration::from_millis(offset_ms);
        assert!(step(&mut state, RestEvent::Drew { now, low: false }).is_empty());
        assert_eq!(
            state.wake_deadline(false, true, now),
            Some(now + REST_AFTER),
            "settled idle deadline at +{offset_ms} ms must equal exact t_draw + REST_AFTER",
        );
    }

    // Waking at that exact deadline emits GiveBackUnused immediately and clears the wake timer.
    let final_draw = t0 + Duration::from_millis(29_016);
    let due = state
        .wake_deadline(false, true, final_draw)
        .expect("settled idle due");
    assert_eq!(due, final_draw + REST_AFTER);
    assert_eq!(
        step(&mut state, RestEvent::Woke { now: due })
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused],
    );
    assert_eq!(state, Rest::Idle);
    assert_eq!(state.wake_deadline(false, true, due), None);
}

#[test]
fn unpaced_wake_deadline_quantizes_to_stable_one_second_steps_and_keeps_low_memory_exact() {
    let t0 = crate::time::now();
    let mut state = Rest::default();
    assert!(
        step(
            &mut state,
            RestEvent::Drew {
                now: t0,
                low: false
            }
        )
        .is_empty()
    );

    // Across 120 active unpaced frames in (t0, t0 + 1s], wake_deadline(false, false, ..) stays
    // constant instead of reprogramming the OS wait timer every frame.
    let mut distinct = Vec::new();
    for frame in 1..=120u64 {
        let now = t0 + Duration::from_millis(frame * 8);
        assert!(step(&mut state, RestEvent::Drew { now, low: false }).is_empty());
        let exact = state.deadline().expect("drawing deadline");
        let wake = state
            .wake_deadline(false, false, now)
            .expect("unpaced active wake deadline");
        assert!(wake >= exact);
        assert!(wake.saturating_duration_since(exact) < Duration::from_secs(1));
        if distinct.last() != Some(&wake) {
            distinct.push(wake);
        }
    }
    assert_eq!(
        distinct.len(),
        1,
        "all active unpaced frames within one second must share one WaitUntil deadline",
    );

    // Also exercise the due > soft_due branch (29 s of drawing pushes due past 30 s anchor).
    let late = t0 + Duration::from_secs(29);
    let mut late_distinct = Vec::new();
    for frame in 1..=60u64 {
        let now = late + Duration::from_millis(frame * 16);
        assert!(step(&mut state, RestEvent::Drew { now, low: false }).is_empty());
        let exact = state.deadline().expect("late drawing deadline");
        let wake = state
            .wake_deadline(false, false, now)
            .expect("late unpaced active wake deadline");
        assert!(wake >= exact);
        assert!(wake.saturating_duration_since(exact) < Duration::from_secs(1));
        if late_distinct.last() != Some(&wake) {
            late_distinct.push(wake);
        }
    }
    assert_eq!(
        late_distinct.len(),
        1,
        "active unpaced frames past soft_due within one second must also share one deadline",
    );

    // Under low-memory pressure (PRESSED_AFTER), wake_deadline skips upward quantization even
    // while active so memory reclamation never waits an extra second.
    let pressed_at = late + Duration::from_millis(1234);
    assert!(
        step(
            &mut state,
            RestEvent::Drew {
                now: pressed_at,
                low: true
            }
        )
        .is_empty()
    );
    assert_eq!(
        state.wake_deadline(false, false, pressed_at),
        Some(pressed_at + PRESSED_AFTER),
        "low-memory deadline must remain exact",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn should_poll_after_resource_drop_polls_on_any_dx12_or_vulkan_vendor_when_resources_dropped() {
    use super::should_poll_after_resource_drop;
    let intel = rune_gpu::present_policy::INTEL_VENDOR_ID;
    let nvidia = 0x10DE_u32;
    let amd = 0x1002_u32;
    for backend in [rune_gpu::Backend::Dx12, rune_gpu::Backend::Vulkan] {
        for vendor in [intel, nvidia, amd, 0x1414, 0] {
            assert!(
                should_poll_after_resource_drop(backend, vendor, true),
                "{backend:?} vendor {vendor:#x} must poll after dropping GPU resources",
            );
            assert!(
                !should_poll_after_resource_drop(backend, vendor, false),
                "{backend:?} vendor {vendor:#x} must skip post-drop poll when nothing dropped",
            );
        }
    }
    for backend in [
        rune_gpu::Backend::Metal,
        rune_gpu::Backend::Gl,
        rune_gpu::Backend::BrowserWebGpu,
        rune_gpu::Backend::Noop,
    ] {
        assert!(!should_poll_after_resource_drop(backend, intel, true));
        assert!(!should_poll_after_resource_drop(backend, nvidia, true));
        assert!(!should_poll_after_resource_drop(backend, amd, true));
    }
}
