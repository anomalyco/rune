use std::time::Duration;

use super::{
    PRESSED_AFTER, REST_AFTER, Rest, RestEffect, RestEvent, SUSTAINED_TRIM_AFTER,
    after_draw_events, step, step_with_delay,
};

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

#[test]
fn custom_rest_after_avoids_mid_interval_wakes_and_preserves_low_memory_and_sustained_trim() {
    assert_eq!(REST_AFTER, Duration::from_secs(2));
    assert_eq!(PRESSED_AFTER, Duration::from_secs(1));
    assert_eq!(SUSTAINED_TRIM_AFTER, Duration::from_secs(30));

    let t0 = crate::time::now();
    let ten_s = Duration::from_secs(10);
    let mut state = Rest::default();

    // Default step remains unchanged at REST_AFTER (2 s).
    assert!(step(&mut state, RestEvent::Drew { now: t0, low: false }).is_empty());
    assert_eq!(state.deadline(), Some(t0 + REST_AFTER));
    assert_eq!(
        step(&mut state, RestEvent::Unseen)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackAll],
    );
    assert_eq!(state, Rest::Rested);

    // A 3 s-cadence panel configured with rest_after = 10 s draws 12 cycles (36 s) with ZERO
    // mid-interval rest wakes, while still emitting sustained TrimUnused at 30 s.
    assert!(step_with_delay(&mut state, RestEvent::Drew { now: t0, low: false }, ten_s).is_empty());
    assert_eq!(state.deadline(), Some(t0 + ten_s));
    assert_eq!(state.wake_deadline(false, true, t0), Some(t0 + ten_s));

    let mut trims = Vec::new();
    for cycle in 1..=12u64 {
        let prev = t0 + Duration::from_secs((cycle - 1) * 3);
        let now = t0 + Duration::from_secs(cycle * 3);
        let wake = state
            .wake_deadline(false, true, prev)
            .expect("armed rest deadline");
        assert!(
            wake > now,
            "3 s cadence with 10 s rest_after must not schedule a mid-interval rest wake (cycle {cycle})",
        );
        // No idle rest fires at the old 2 s mark between 3 s redraws.
        assert!(
            step_with_delay(&mut state, RestEvent::Woke { now: prev + REST_AFTER }, ten_s)
                .is_empty(),
            "old 2 s mark must not fire GiveBackUnused when rest_after is 10 s",
        );
        let eff: Vec<_> = step_with_delay(&mut state, RestEvent::Woke { now }, ten_s)
            .into_iter()
            .collect();
        if !eff.is_empty() {
            assert_eq!(eff, vec![RestEffect::TrimUnused]);
            assert!(matches!(state, Rest::Drawing { .. }));
            trims.push(cycle * 3);
        }
        assert!(
            step_with_delay(&mut state, RestEvent::Drew { now, low: false }, ten_s).is_empty()
        );
        assert_eq!(state.deadline(), Some(now + ten_s));
    }
    assert_eq!(
        trims,
        vec![30],
        "sustained 30 s TrimUnused cadence remains intact"
    );

    // Once redraws stop, idle rest fires at the configured 10 s delay and arms no further timer.
    let last = t0 + Duration::from_secs(36);
    assert!(
        step_with_delay(
            &mut state,
            RestEvent::Woke {
                now: last + ten_s - Duration::from_millis(1)
            },
            ten_s,
        )
        .is_empty()
    );
    assert_eq!(
        step_with_delay(&mut state, RestEvent::Woke { now: last + ten_s }, ten_s)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused],
    );
    assert_eq!(state, Rest::Idle);
    assert_eq!(state.deadline(), None);

    // Low-memory pressure still clamps via PRESSED_AFTER.min(rest_after).
    let t_low = last + Duration::from_secs(15);
    assert!(
        step_with_delay(&mut state, RestEvent::Drew { now: t_low, low: true }, ten_s).is_empty()
    );
    assert_eq!(state.deadline(), Some(t_low + PRESSED_AFTER));
    assert_eq!(
        state.wake_deadline(false, true, t_low),
        Some(t_low + PRESSED_AFTER)
    );
    assert_eq!(
        step_with_delay(
            &mut state,
            RestEvent::Woke {
                now: t_low + PRESSED_AFTER
            },
            ten_s,
        )
        .into_iter()
        .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused],
    );

    // A shorter custom rest_after (< PRESSED_AFTER) stays clamped at rest_after under low memory.
    let short = Duration::from_millis(400);
    let t_short = t_low + Duration::from_secs(5);
    assert!(
        step_with_delay(&mut state, RestEvent::Drew { now: t_short, low: true }, short).is_empty()
    );
    assert_eq!(state.deadline(), Some(t_short + short));

    // Unseen still gives back everything immediately regardless of rest_after.
    let t_unseen = t_short + Duration::from_secs(1);
    assert!(
        step_with_delay(&mut state, RestEvent::Drew { now: t_unseen, low: false }, ten_s)
            .is_empty()
    );
    assert_eq!(
        step_with_delay(&mut state, RestEvent::Unseen, ten_s)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackAll],
    );
    assert_eq!(state, Rest::Rested);
}

#[test]
fn rest_after_builders_preserve_default_and_plumb_through_window_options_and_specs() {
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<crate::WindowOptions>() <= 64);

    let ten_s = Duration::from_secs(10);
    let five_s = Duration::from_secs(5);
    let make_spec = || crate::AppSpec::new("Panel", (320.0, 200.0), || (), |_, _| crate::el());

    assert_eq!(crate::App::new(make_spec()).rest_after, REST_AFTER);
    assert_eq!(
        crate::App::new(make_spec()).rest_after(ten_s).rest_after,
        ten_s
    );
    assert_eq!(
        crate::WindowSpec::new("panel", make_spec()).app.rest_after,
        REST_AFTER
    );
    assert_eq!(
        crate::WindowSpec::new("panel", make_spec())
            .rest_after(ten_s)
            .app
            .rest_after,
        ten_s
    );

    let opts = crate::WindowOptions::default().rest_after(ten_s);
    assert_eq!(opts.rest_after_override(), Some(ten_s));

    // App::window_options unpacks rest_after without keeping Box<WindowOptionsExtra>.
    let app_from_opts = crate::App::new(make_spec()).window_options(opts.clone());
    assert_eq!(app_from_opts.rest_after, ten_s);
    assert!(app_from_opts.window_options.extra.is_none());

    // Subsequent WindowOptions without rest_after preserves App::rest_after / WindowSpec::rest_after.
    let app_preserved = crate::App::new(make_spec())
        .rest_after(ten_s)
        .window_options(crate::WindowOptions::default().transparent(true));
    assert_eq!(app_preserved.rest_after, ten_s);
    let spec_preserved = crate::WindowSpec::new("panel", make_spec())
        .rest_after(ten_s)
        .options(crate::WindowOptions::default().transparent(true));
    assert_eq!(spec_preserved.app.rest_after, ten_s);

    // Chaining .rest_after(...) after a WindowSpec literal flushes pending options first so later wins.
    let spec_overridden = crate::WindowSpec {
        key: "lit".into(),
        app: crate::App::new(make_spec()),
        options: opts.clone(),
        on_created: None,
    }
    .rest_after(five_s);
    assert!(spec_overridden.options.extra.is_none());
    assert_eq!(spec_overridden.app.rest_after, five_s);

    // SharedWindowSpec & SharedWindowDefaults plumbing.
    let default_shared =
        crate::SharedWindowSpec::new("s", "S", (320.0, 200.0), |_: &(), _| crate::el());
    assert_eq!(default_shared.rest_after, None);
    let via_builder =
        crate::SharedWindowSpec::new("s", "S", (320.0, 200.0), |_: &(), _| crate::el())
            .rest_after(ten_s)
            .options(crate::WindowOptions::default().transparent(true));
    assert_eq!(via_builder.rest_after, Some(ten_s));
    let via_opts =
        crate::SharedWindowSpec::new("s", "S", (320.0, 200.0), |_: &(), _| crate::el())
            .options(opts);
    assert_eq!(via_opts.rest_after, Some(ten_s));

    assert_eq!(crate::app::shared_runtime::SharedWindowDefaults::default().rest_after, REST_AFTER);
    assert_eq!(
        crate::app::shared_runtime::SharedWindowDefaults::from_app(
            &crate::App::new(make_spec()).rest_after(ten_s)
        )
        .rest_after,
        ten_s
    );
}

#[test]
fn duration_max_rest_after_does_not_panic_and_keeps_low_memory_and_sustained_trim() {
    let t0 = crate::time::now();
    let mut state = Rest::default();

    // Extreme Duration::MAX must not panic on Instant addition or wake quantization.
    assert!(
        step_with_delay(
            &mut state,
            RestEvent::Drew {
                now: t0,
                low: false
            },
            Duration::MAX,
        )
        .is_empty()
    );
    let due = state.deadline().expect("armed fallback deadline");
    assert!(
        due > t0 + Duration::from_secs(3600),
        "overflow fallback deadline must remain far in the future",
    );
    assert_eq!(state.wake_deadline(false, true, t0), Some(due));
    assert!(state.wake_deadline(false, false, t0).is_some());

    // Sustained 30 s soft trim still fires normally.
    assert_eq!(
        step_with_delay(
            &mut state,
            RestEvent::Woke {
                now: t0 + SUSTAINED_TRIM_AFTER
            },
            Duration::MAX,
        )
        .into_iter()
        .collect::<Vec<_>>(),
        vec![RestEffect::TrimUnused],
    );
    assert!(matches!(state, Rest::Drawing { .. }));

    // Low-memory pressure still clamps to PRESSED_AFTER (1 s) even with Duration::MAX.
    let t_low = t0 + Duration::from_secs(35);
    assert!(
        step_with_delay(
            &mut state,
            RestEvent::Drew {
                now: t_low,
                low: true
            },
            Duration::MAX,
        )
        .is_empty()
    );
    assert_eq!(state.deadline(), Some(t_low + PRESSED_AFTER));

    // Unseen still gives back everything immediately.
    assert_eq!(
        step_with_delay(&mut state, RestEvent::Unseen, Duration::MAX)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackAll],
    );
    assert_eq!(state, Rest::Rested);
}

#[test]
fn after_draw_events_refresh_due_before_woke_and_preserve_sustained_trim() {
    let step_after_draw = |state: &mut Rest, now, low| -> Vec<RestEffect> {
        after_draw_events(now, low)
            .into_iter()
            .flat_map(|event| step(state, event))
            .collect()
    };

    let t0 = crate::time::now();
    let mut state = Rest::default();
    assert!(step_after_draw(&mut state, t0, false).is_empty());
    let initial_due = t0 + REST_AFTER;
    assert_eq!(state.deadline(), Some(initial_due));

    // An active frame arriving right at `due` (e.g. delayed rAF) refreshes `due` without resting.
    assert!(step_after_draw(&mut state, initial_due, false).is_empty());
    assert_eq!(state.deadline(), Some(initial_due + REST_AFTER));
    assert!(matches!(state, Rest::Drawing { .. }));

    // A slow frame strictly past `due` (< SUSTAINED_TRIM_AFTER) still avoids GiveBackUnused and
    // preserves the original `soft_due` deadline.
    let slow = initial_due + REST_AFTER + Duration::from_secs(3);
    assert!(slow < t0 + SUSTAINED_TRIM_AFTER);
    assert!(step_after_draw(&mut state, slow, false).is_empty());
    assert_eq!(
        state,
        Rest::Drawing {
            due: slow + REST_AFTER,
            soft_due: t0 + SUSTAINED_TRIM_AFTER,
        },
    );

    // Once `now >= soft_due` on a later active frame (even after another >= REST_AFTER gap),
    // `TrimUnused` still fires once and re-arms `soft_due` while staying in `Drawing`.
    let trim_at = t0 + SUSTAINED_TRIM_AFTER;
    assert_eq!(
        step_after_draw(&mut state, trim_at, false),
        vec![RestEffect::TrimUnused],
    );
    assert_eq!(
        state,
        Rest::Drawing {
            due: trim_at + REST_AFTER,
            soft_due: trim_at + SUSTAINED_TRIM_AFTER,
        },
    );

    // An idle wake without a draw still emits GiveBackUnused at the refreshed `due`.
    let idle_at = trim_at + REST_AFTER;
    assert_eq!(
        step(&mut state, RestEvent::Woke { now: idle_at })
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused],
    );
    assert_eq!(state, Rest::Idle);

    // Under low-memory pressure, an active frame at `PRESSED_AFTER` also refreshes `due`.
    let t_low = idle_at + Duration::from_secs(5);
    assert!(step_after_draw(&mut state, t_low, true).is_empty());
    assert!(step_after_draw(&mut state, t_low + PRESSED_AFTER, true).is_empty());
    assert_eq!(state.deadline(), Some(t_low + PRESSED_AFTER + PRESSED_AFTER));

    // Stepping with a post-present timestamp after a slow render (> REST_AFTER) keeps `Drawing`
    // across an immediate post-present `Woke` (e.g. `about_to_wait`).
    let frame_start = t_low + Duration::from_secs(10);
    let present_now = frame_start + REST_AFTER + Duration::from_millis(500);
    assert!(step_after_draw(&mut state, present_now, false).is_empty());
    assert!(step(&mut state, RestEvent::Woke { now: present_now }).is_empty());
    assert_eq!(state.deadline(), Some(present_now + REST_AFTER));
}

#[test]
fn after_draw_events_with_zero_rest_after_keep_drawing_and_trim_until_woke() {
    let step_after_draw = |state: &mut Rest, now, low| -> Vec<RestEffect> {
        after_draw_events(now, low)
            .into_iter()
            .flat_map(|event| step_with_delay(state, event, Duration::ZERO))
            .collect()
    };

    let t0 = crate::time::now();
    let mut state = Rest::default();
    assert!(
        step_with_delay(&mut state, RestEvent::CheckSustainedTrim { now: t0 }, Duration::ZERO)
            .is_empty()
    );
    assert_eq!(state, Rest::Rested);

    // `rest_after(Duration::ZERO)` arms `due == now` without immediately emitting `GiveBackUnused`.
    assert!(step_after_draw(&mut state, t0, false).is_empty());
    assert_eq!(state, Rest::Drawing { due: t0, soft_due: t0 + SUSTAINED_TRIM_AFTER });

    // A later draw before `soft_due` (including under low memory) stays `Drawing` and preserves
    // `soft_due`.
    let mid = t0 + Duration::from_secs(10);
    assert!(step_after_draw(&mut state, mid, true).is_empty());
    assert_eq!(state, Rest::Drawing { due: mid, soft_due: t0 + SUSTAINED_TRIM_AFTER });

    // Reaching `soft_due` emits `TrimUnused` and re-arms `soft_due` while staying `Drawing`.
    let trim_at = t0 + SUSTAINED_TRIM_AFTER;
    assert_eq!(step_after_draw(&mut state, trim_at, false), vec![RestEffect::TrimUnused]);
    assert_eq!(state, Rest::Drawing { due: trim_at, soft_due: trim_at + SUSTAINED_TRIM_AFTER });

    // A subsequent `Woke` at `due == now` still emits `GiveBackUnused` and transitions to `Idle`.
    assert_eq!(
        step_with_delay(&mut state, RestEvent::Woke { now: trim_at }, Duration::ZERO)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused],
    );
    assert_eq!(state, Rest::Idle);

    // `CheckSustainedTrim` while `Idle` is a no-op.
    assert!(
        step_with_delay(
            &mut state,
            RestEvent::CheckSustainedTrim { now: trim_at + SUSTAINED_TRIM_AFTER },
            Duration::ZERO,
        )
        .is_empty()
    );
    assert_eq!(state, Rest::Idle);
}

#[test]
fn ambient_draws_every_33ms_emit_give_back_once_and_stay_idle() {
    let t0 = crate::time::now();
    let mut from_rested = Rest::default();
    let ev = |now, low| RestEvent::AmbientDrew { now, low };
    assert!(step(&mut from_rested, ev(t0, false)).is_empty());
    assert_eq!(from_rested.deadline(), Some(t0 + REST_AFTER));
    let unseen: Vec<_> = step(&mut from_rested, RestEvent::Unseen)
        .into_iter()
        .collect();
    assert_eq!(unseen, vec![RestEffect::GiveBackAll]);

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
    let due = t0 + REST_AFTER;
    let tick = Duration::from_millis(33);
    let mut give_backs = 0usize;
    let mut elapsed = Duration::ZERO;
    while elapsed < Duration::from_secs(10) {
        elapsed += tick;
        let now = t0 + elapsed;
        let woke: Vec<_> = step(&mut state, RestEvent::Woke { now })
            .into_iter()
            .collect();
        if !woke.is_empty() {
            assert_eq!(woke, vec![RestEffect::GiveBackUnused]);
            assert!(now >= due);
            give_backs += 1;
        }
        assert!(step(&mut state, ev(now, false)).is_empty());
        let expected_due = (now < due).then_some(due);
        assert_eq!(state.deadline(), expected_due);
        assert_eq!(state.wake_deadline(false, true, now), expected_due);
        assert_eq!(state.wake_deadline(true, false, now), None);
        if now >= due {
            assert_eq!(state, Rest::Idle);
        }
    }
    assert_eq!(give_backs, 1);

    // Ambient draw right after GiveBackUnused and under low memory does not re-arm rest.
    let after = t0 + elapsed + tick;
    assert!(step(&mut state, ev(after, true)).is_empty());
    assert_eq!(state, Rest::Idle);
    assert_eq!(
        step(&mut state, RestEvent::Unseen)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackAll],
    );

    // A real Drew exits Rested/Idle; AmbientDrew past due leaves Woke to fire once, and
    // low-memory AmbientDrew only tightens an existing deadline.
    let active = after + Duration::from_secs(1);
    let ten_s = Duration::from_secs(10);
    let drew = RestEvent::Drew {
        now: active,
        low: false,
    };
    assert!(step_with_delay(&mut state, drew, ten_s).is_empty());
    assert_eq!(state.deadline(), Some(active + ten_s));
    let press = active + Duration::from_millis(500);
    assert!(step_with_delay(&mut state, ev(press, true), ten_s).is_empty());
    assert_eq!(state.deadline(), Some(press + PRESSED_AFTER));
    let later = press + Duration::from_millis(800);
    assert!(step_with_delay(&mut state, ev(later, true), ten_s).is_empty());
    assert_eq!(state.deadline(), Some(press + PRESSED_AFTER));
    let past = press + PRESSED_AFTER + Duration::from_millis(1);
    assert!(step_with_delay(&mut state, ev(past, false), ten_s).is_empty());
    assert_eq!(state.deadline(), Some(press + PRESSED_AFTER));
    assert_eq!(
        step_with_delay(&mut state, RestEvent::Woke { now: past }, ten_s)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused],
    );
    assert_eq!(state, Rest::Idle);
    let resume = past + Duration::from_secs(1);
    let wake = RestEvent::Drew {
        now: resume,
        low: false,
    };
    assert!(step(&mut state, wake).is_empty());
    assert_eq!(state.deadline(), Some(resume + REST_AFTER));
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn ambient_draw_keeps_rest_filters_active_and_allows_post_rest_rebuild() {
    use crate::frame::stage::FrameExecPath as P;
    use crate::runtime::AnimSource as A;
    use crate::window::host::draw::settle::ambient_draw_keeps_rest as keeps;
    use crate::window::surface::FrameDecision as D;

    let t = crate::time::now();
    let drawing = Rest::Drawing {
        due: t,
        soft_due: t,
    };
    for rest in [drawing, Rest::Idle] {
        assert!(keeps(D::LoopOnly, P::LoopOnly, rest, A::LOOP, false));
        assert!(keeps(D::LoopOnly, P::LoopOnly, rest, A::ICON_ANIM, false));
        assert!(keeps(D::LoopOnly, P::LoopOnly, rest, 0, true));
        assert!(!keeps(D::LoopOnly, P::LoopOnly, rest, 0, false));
        assert!(!keeps(D::Full, P::LoopOnly, rest, A::LOOP, true));
        assert!(!keeps(D::PoseOnly, P::PoseOnly, rest, A::LOOP, true));
        assert!(!keeps(D::LoopOnly, P::Commit, rest, A::LOOP, true));
        assert!(!keeps(D::LoopOnly, P::PoseArm, rest, A::LOOP, true));
        let bad = [
            A::VIDEO,
            A::TRACKS,
            A::LIVE,
            A::SCROLL,
            A::GROWTH,
            A::REVEAL,
            A::CARET_PULSE,
            A::SHADER_CLOCK,
            A::VIRTUAL_FILL,
            A::TEXT_FILL,
        ];
        for src in bad {
            assert!(!keeps(D::LoopOnly, P::LoopOnly, rest, A::LOOP | src, true));
        }
    }
    assert!(!keeps(D::LoopOnly, P::PaintKeep, drawing, A::LOOP, true));
    assert!(keeps(D::LoopOnly, P::PaintKeep, Rest::Idle, A::LOOP, true));
    assert!(keeps(D::LoopOnly, P::IdlePaintSkip, Rest::Idle, 0, true));
}
