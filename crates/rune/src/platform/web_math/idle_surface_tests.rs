use std::time::Duration;

use crate::time::Instant;

use super::*;

fn t0() -> Instant {
    rune_core::time::now()
}

fn cfg_auto(secs: u64) -> WebIdleSurfaceConfig {
    WebIdleSurfaceConfig {
        auto_after: Some(Duration::from_secs(secs)),
        allow_release: true,
    }
}

fn cfg_manual_only() -> WebIdleSurfaceConfig {
    WebIdleSurfaceConfig {
        auto_after: None,
        allow_release: true,
    }
}

#[test]
fn config_matrix_app_island_chromium_backend_and_js_overrides() {
    let default_3s = Some(DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE);
    assert_eq!(DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE, Duration::from_secs(3));

    // Default App (3s) on Chromium WebGPU -> enabled at 3s.
    assert_eq!(
        resolve_web_idle_surface_reconfigure(default_3s, None, true, true, IdleReconfigureJsOverride::Unset),
        WebIdleSurfaceConfig { auto_after: default_3s, allow_release: true },
    );

    // App None or ZERO disables automatic timer while keeping explicit release on WebGPU.
    assert_eq!(
        resolve_web_idle_surface_reconfigure(None, None, true, true, IdleReconfigureJsOverride::Unset),
        cfg_manual_only(),
    );
    assert_eq!(
        resolve_web_idle_surface_reconfigure(Some(Duration::ZERO), None, true, true, IdleReconfigureJsOverride::Unset),
        cfg_manual_only(),
    );

    // WebIsland inheritance: None inherits App, Some(Some(d)) overrides, Some(None)/Some(ZERO) opts out.
    assert_eq!(
        resolve_web_idle_surface_reconfigure(default_3s, Some(Some(Duration::from_secs(7))), true, true, IdleReconfigureJsOverride::Unset),
        WebIdleSurfaceConfig { auto_after: Some(Duration::from_secs(7)), allow_release: true },
    );
    assert_eq!(
        resolve_web_idle_surface_reconfigure(default_3s, Some(None), true, true, IdleReconfigureJsOverride::Unset),
        cfg_manual_only(),
    );
    assert_eq!(
        resolve_web_idle_surface_reconfigure(default_3s, Some(Some(Duration::ZERO)), true, true, IdleReconfigureJsOverride::Unset),
        cfg_manual_only(),
    );
    assert_eq!(
        resolve_web_idle_surface_reconfigure(None, Some(Some(Duration::from_millis(750))), true, true, IdleReconfigureJsOverride::Unset),
        WebIdleSurfaceConfig { auto_after: Some(Duration::from_millis(750)), allow_release: true },
    );

    // Non-Chromium WebGPU: automatic reclaim off by default, even under Enable / After; manual release allowed.
    for js in [
        IdleReconfigureJsOverride::Unset,
        IdleReconfigureJsOverride::Enable,
        IdleReconfigureJsOverride::After(Duration::from_millis(500)),
    ] {
        assert_eq!(
            resolve_web_idle_surface_reconfigure(default_3s, None, true, false, js),
            cfg_manual_only(),
        );
    }

    // "force", "force:<ms>", and "force:0" bypass Chromium check on WebGPU only.
    assert_eq!(
        resolve_web_idle_surface_reconfigure(default_3s, None, true, false, parse_idle_reconfigure_override_str("force")),
        WebIdleSurfaceConfig { auto_after: default_3s, allow_release: true },
    );
    assert_eq!(
        resolve_web_idle_surface_reconfigure(None, None, true, false, parse_idle_reconfigure_override_str("FORCE")),
        WebIdleSurfaceConfig { auto_after: default_3s, allow_release: true },
    );
    assert_eq!(
        resolve_web_idle_surface_reconfigure(default_3s, None, true, false, parse_idle_reconfigure_override_str("force:500")),
        WebIdleSurfaceConfig { auto_after: Some(Duration::from_millis(500)), allow_release: true },
    );
    assert_eq!(
        resolve_web_idle_surface_reconfigure(default_3s, None, true, false, parse_idle_reconfigure_override_str("force:2s")),
        WebIdleSurfaceConfig { auto_after: Some(Duration::from_secs(2)), allow_release: true },
    );
    assert_eq!(
        resolve_web_idle_surface_reconfigure(default_3s, None, true, false, parse_idle_reconfigure_override_str("force:0")),
        WebIdleSurfaceConfig { auto_after: Some(Duration::ZERO), allow_release: true },
    );

    // Non-WebGPU (WebGL2 / CPU 2D): ALWAYS completely disabled, even with force / force:0 / force:500 / true.
    for js in [
        IdleReconfigureJsOverride::Unset,
        IdleReconfigureJsOverride::Enable,
        IdleReconfigureJsOverride::After(Duration::from_millis(200)),
        IdleReconfigureJsOverride::Force(None),
        IdleReconfigureJsOverride::Force(Some(Duration::from_millis(200))),
        IdleReconfigureJsOverride::Force(Some(Duration::ZERO)),
    ] {
        assert_eq!(
            resolve_web_idle_surface_reconfigure(default_3s, None, false, true, js),
            WebIdleSurfaceConfig::DISABLED,
        );
    }

    // Hard kill-switch disables both automatic reclaim and explicit release on Chromium WebGPU.
    for raw in ["false", "FALSE", "0", "off", "Off", "no", "none", "0ms", "0s"] {
        assert_eq!(parse_idle_reconfigure_override_str(raw), IdleReconfigureJsOverride::Disable, "raw={raw}");
        assert_eq!(
            resolve_web_idle_surface_reconfigure(default_3s, None, true, true, parse_idle_reconfigure_override_str(raw)),
            WebIdleSurfaceConfig::DISABLED,
        );
    }
    assert_eq!(parse_idle_reconfigure_override_number(0.0), IdleReconfigureJsOverride::Disable);
    assert_eq!(parse_idle_reconfigure_override_number(450.0), IdleReconfigureJsOverride::After(Duration::from_millis(450)));
    assert_eq!(parse_idle_reconfigure_override_number(-10.0), IdleReconfigureJsOverride::Unset);
    assert_eq!(parse_idle_reconfigure_override_number(f64::NAN), IdleReconfigureJsOverride::Unset);
    assert_eq!(parse_idle_reconfigure_override_number(f64::INFINITY), IdleReconfigureJsOverride::Unset);

    // Truthy string tokens enable using configured delay or 3s default.
    for raw in ["true", "TRUE", "1", "on", "auto", "yes"] {
        let parsed = parse_idle_reconfigure_override_str(raw);
        assert_eq!(parsed, IdleReconfigureJsOverride::Enable, "raw={raw}");
        assert_eq!(
            resolve_web_idle_surface_reconfigure(None, None, true, true, parsed),
            WebIdleSurfaceConfig { auto_after: default_3s, allow_release: true },
        );
        assert_eq!(
            resolve_web_idle_surface_reconfigure(Some(Duration::from_secs(5)), None, true, true, parsed),
            WebIdleSurfaceConfig { auto_after: Some(Duration::from_secs(5)), allow_release: true },
        );
    }

    // Positive ms/s string parsing and malformed input rejection.
    assert_eq!(parse_idle_reconfigure_override_str("750"), IdleReconfigureJsOverride::After(Duration::from_millis(750)));
    assert_eq!(parse_idle_reconfigure_override_str("750ms"), IdleReconfigureJsOverride::After(Duration::from_millis(750)));
    assert_eq!(parse_idle_reconfigure_override_str("1.5s"), IdleReconfigureJsOverride::After(Duration::from_millis(1500)));
    assert_eq!(parse_idle_reconfigure_override_str("force:250ms"), IdleReconfigureJsOverride::Force(Some(Duration::from_millis(250))));
    assert_eq!(parse_idle_reconfigure_override_str("force:0ms"), IdleReconfigureJsOverride::Force(Some(Duration::ZERO)));
    assert_eq!(parse_idle_reconfigure_override_str(""), IdleReconfigureJsOverride::Unset);
    assert_eq!(parse_idle_reconfigure_override_str("bogus"), IdleReconfigureJsOverride::Unset);
    assert_eq!(parse_idle_reconfigure_override_str("force:bogus"), IdleReconfigureJsOverride::Unset);
    assert_eq!(parse_idle_reconfigure_override_str("-500"), IdleReconfigureJsOverride::Unset);
    assert_eq!(parse_idle_reconfigure_override_str("+500"), IdleReconfigureJsOverride::Unset);
}

#[test]
fn static_single_frame_canvas_arms_zero_timers_and_ignores_blur_or_release() {
    let base = t0();
    let cfg = cfg_auto(3);
    let mut state = IdleSurfaceState::default();
    assert_eq!(state, IdleSurfaceState::Cold);
    assert_eq!(state.wake_deadline(false, true, base), None);

    // 1st present on gen 1 -> SingleBuffer { configure_gen: 1 } with ZERO armed timers.
    let eff = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1 }, cfg);
    assert!(eff.is_empty());
    assert_eq!(state, IdleSurfaceState::SingleBuffer { configure_gen: 1 });
    assert_eq!(state.wake_deadline(false, true, base), None);
    assert_eq!(state.wake_deadline(false, false, base), None);

    // Advancing time, blurring, or explicitly releasing on a single-buffer surface is a pure no-op.
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::Tick { now: base + Duration::from_secs(60) }, cfg).is_empty());
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::WindowBlurred, cfg).is_empty());
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::ReleaseRequested, cfg).is_empty());
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::BeginRafReclaim { current_gen: 1 }, cfg).is_empty());
    assert_eq!(state, IdleSurfaceState::SingleBuffer { configure_gen: 1 });
}

#[test]
fn multi_frame_debounce_and_wake_deadline_quantization() {
    let base = t0();
    let cfg = cfg_auto(3);
    let mut state = IdleSurfaceState::Cold;

    // 1st present -> SingleBuffer.
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1 }, cfg);
    // 2nd present at t+100ms -> Armed { due: t+3.1s, anchor: t+0.1s }.
    let t1 = base + Duration::from_millis(100);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: t1, configure_gen: 1 }, cfg);
    assert_eq!(
        state,
        IdleSurfaceState::Armed {
            configure_gen: 1,
            due: t1 + Duration::from_secs(3),
            anchor: t1,
        }
    );

    // While paced == true (rAF armed), wake_deadline returns None for zero timer churn.
    assert_eq!(state.wake_deadline(true, false, t1), None);
    assert_eq!(state.wake_deadline(true, true, t1), None);

    // While settled idle == true, wake_deadline returns exact `due`.
    assert_eq!(state.wake_deadline(false, true, t1), Some(t1 + Duration::from_secs(3)));

    // 3rd present at t+400ms debounces `due` to t+3.4s while keeping `anchor = t+0.1s`.
    let t2 = base + Duration::from_millis(400);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: t2, configure_gen: 1 }, cfg);
    assert_eq!(
        state,
        IdleSurfaceState::Armed {
            configure_gen: 1,
            due: t2 + Duration::from_secs(3),
            anchor: t1,
        }
    );

    // Unpaced under FrameCap (paced == false, idle == false): quantizes upward to whole-second
    // grid anchored at `t1`: `t2 + 3s = t1 + 3.3s` rounds up to `t1 + 4.0s`.
    assert_eq!(state.wake_deadline(false, false, t2), Some(t1 + Duration::from_secs(4)));
    // Another frame at t+800ms (`t1 + 3.7s`) stays on the exact same quantized grid `t1 + 4.0s`!
    let t3 = base + Duration::from_millis(800);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: t3, configure_gen: 1 }, cfg);
    assert_eq!(state.wake_deadline(false, false, t3), Some(t1 + Duration::from_secs(4)));
    // Once within 1s of due (or settled idle), returns exact `due`.
    assert_eq!(state.wake_deadline(false, true, t3), Some(t3 + Duration::from_secs(3)));
    assert_eq!(
        state.wake_deadline(false, false, t3 + Duration::from_millis(2500)),
        Some(t3 + Duration::from_secs(3)),
    );

    // Tick before due is a no-op.
    assert!(
        step_idle_surface(&mut state, IdleSurfaceEvent::Tick { now: t3 + Duration::from_millis(2999) }, cfg)
            .is_empty()
    );
    assert!(matches!(state, IdleSurfaceState::Armed { .. }));
}

#[test]
fn reclaim_cycle_has_no_self_rearm_loop_and_rearms_after_single_post_rest_interaction() {
    let base = t0();
    let cfg = cfg_auto(3);
    let mut state = IdleSurfaceState::Cold;

    // Frame 1 & Frame 2 on gen 1 -> Armed.
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1 }, cfg);
    let t_burst = base + Duration::from_millis(50);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: t_burst, configure_gen: 1 }, cfg);

    // Idle 3s -> Tick emits RequestRedraw and transitions to PendingReclaim { configure_gen: 1 }.
    let t_due = t_burst + Duration::from_secs(3);
    let tick_eff: Vec<_> = step_idle_surface(&mut state, IdleSurfaceEvent::Tick { now: t_due }, cfg)
        .into_iter()
        .collect();
    assert_eq!(tick_eff, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 1 });
    assert_eq!(state.wake_deadline(false, true, t_due), None);

    // Inside rAF: BeginRafReclaim emits ReconfigureNow and resets to Cold.
    let raf_eff: Vec<_> =
        step_idle_surface(&mut state, IdleSurfaceEvent::BeginRafReclaim { current_gen: 1 }, cfg)
            .into_iter()
            .collect();
    assert_eq!(raf_eff, vec![IdleSurfaceEffect::ReconfigureNow]);
    assert_eq!(state, IdleSurfaceState::Cold);

    // Host ran unconfigure (gen 2) + configure (gen 3) and painted the reclaim frame on gen 3.
    // Critical invariant: 1st present on gen 3 lands in SingleBuffer with ZERO armed timers (no loop!).
    let t_reclaim = t_due + Duration::from_millis(16);
    let _ = step_idle_surface(
        &mut state,
        IdleSurfaceEvent::Presented { now: t_reclaim, configure_gen: 3 },
        cfg,
    );
    assert_eq!(state, IdleSurfaceState::SingleBuffer { configure_gen: 3 });
    assert_eq!(state.wake_deadline(false, true, t_reclaim), None);
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::Tick { now: t_reclaim + Duration::from_secs(30) }, cfg).is_empty());

    // Post-rest single interaction: 10s later user clicks once and 1 frame presents on gen 3.
    // Because that is the 2nd present on gen 3, Chromium allocated a 2nd swap buffer -> re-arms!
    let t_click = t_reclaim + Duration::from_secs(10);
    let _ = step_idle_surface(
        &mut state,
        IdleSurfaceEvent::Presented { now: t_click, configure_gen: 3 },
        cfg,
    );
    assert_eq!(
        state,
        IdleSurfaceState::Armed {
            configure_gen: 3,
            due: t_click + Duration::from_secs(3),
            anchor: t_click,
        }
    );
    assert_eq!(state.wake_deadline(false, true, t_click), Some(t_click + Duration::from_secs(3)));

    // 3s after the single interaction, reclaim fires cleanly again.
    let eff2: Vec<_> = step_idle_surface(
        &mut state,
        IdleSurfaceEvent::Tick { now: t_click + Duration::from_secs(3) },
        cfg,
    )
    .into_iter()
    .collect();
    assert_eq!(eff2, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 3 });
}

#[test]
fn mid_flight_external_reconfigure_cancels_stale_pending_reclaim() {
    let base = t0();
    let cfg = cfg_auto(3);
    let mut state = IdleSurfaceState::Cold;

    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1 }, cfg);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1 }, cfg);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::WindowBlurred, cfg);
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 1 });

    // Before rAF ran, a resize or surface recovery bumped configure_gen from 1 -> 2.
    let raf_eff = step_idle_surface(&mut state, IdleSurfaceEvent::BeginRafReclaim { current_gen: 2 }, cfg);
    assert!(raf_eff.is_empty());
    assert_eq!(state, IdleSurfaceState::Cold);

    // Presenting directly on a newer configure_gen while Armed also resets to SingleBuffer.
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 2 }, cfg);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 2 }, cfg);
    assert!(matches!(state, IdleSurfaceState::Armed { configure_gen: 2, .. }));
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 5 }, cfg);
    assert_eq!(state, IdleSurfaceState::SingleBuffer { configure_gen: 5 });
}

#[test]
fn blur_manual_release_kill_switch_hide_reset_and_force_zero() {
    let base = t0();

    // 1. WindowBlurred triggers PendingReclaim from Armed, deduplicates repeat blurs, and is a no-op when untimed.
    let cfg = cfg_auto(3);
    let mut state = IdleSurfaceState::Cold;
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1 }, cfg);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1 }, cfg);
    let blur1: Vec<_> = step_idle_surface(&mut state, IdleSurfaceEvent::WindowBlurred, cfg).into_iter().collect();
    assert_eq!(blur1, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 1 });
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::WindowBlurred, cfg).is_empty());

    // 2. Manual-only config (App::web_idle_surface_reconfigure(None) or non-Chromium WebGPU):
    // 2nd present -> MultiBufferUntimed (zero timers, blur ignored, explicit ReleaseRequested works).
    let manual = cfg_manual_only();
    let mut state = IdleSurfaceState::Cold;
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 4 }, manual);
    assert_eq!(state, IdleSurfaceState::SingleBuffer { configure_gen: 4 });
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 4 }, manual);
    assert_eq!(state, IdleSurfaceState::MultiBufferUntimed { configure_gen: 4 });
    assert_eq!(state.wake_deadline(false, true, base), None);
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::WindowBlurred, manual).is_empty());
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::Tick { now: base + Duration::from_secs(60) }, manual).is_empty());
    let rel: Vec<_> = step_idle_surface(&mut state, IdleSurfaceEvent::ReleaseRequested, manual).into_iter().collect();
    assert_eq!(rel, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 4 });
    let raf: Vec<_> = step_idle_surface(&mut state, IdleSurfaceEvent::BeginRafReclaim { current_gen: 4 }, manual).into_iter().collect();
    assert_eq!(raf, vec![IdleSurfaceEffect::ReconfigureNow]);
    assert_eq!(state, IdleSurfaceState::Cold);

    // 3. Hard kill-switch (WebIdleSurfaceConfig::DISABLED): everything stays Cold with zero effects.
    let mut killed = IdleSurfaceState::Armed {
        configure_gen: 1,
        due: base,
        anchor: base,
    };
    for ev in [
        IdleSurfaceEvent::Presented { now: base, configure_gen: 1 },
        IdleSurfaceEvent::Tick { now: base + Duration::from_secs(10) },
        IdleSurfaceEvent::WindowBlurred,
        IdleSurfaceEvent::ReleaseRequested,
        IdleSurfaceEvent::BeginRafReclaim { current_gen: 1 },
    ] {
        assert!(step_idle_surface(&mut killed, ev, WebIdleSurfaceConfig::DISABLED).is_empty());
        assert_eq!(killed, IdleSurfaceState::Cold);
    }

    // 4. Reset (hide / unconfigure / resize / device loss) clears any state to Cold.
    let mut hidden = IdleSurfaceState::PendingReclaim { configure_gen: 7 };
    assert!(step_idle_surface(&mut hidden, IdleSurfaceEvent::Reset, cfg).is_empty());
    assert_eq!(hidden, IdleSurfaceState::Cold);

    // 5. "force:0" reclaims immediately after 2nd present without spinning on 1st present.
    let force_zero = resolve_web_idle_surface_reconfigure(
        Some(DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE),
        None,
        true,
        false,
        parse_idle_reconfigure_override_str("force:0"),
    );
    let mut fz = IdleSurfaceState::Cold;
    let _ = step_idle_surface(&mut fz, IdleSurfaceEvent::Presented { now: base, configure_gen: 1 }, force_zero);
    assert_eq!(fz, IdleSurfaceState::SingleBuffer { configure_gen: 1 });
    assert_eq!(fz.wake_deadline(false, true, base), None);
    let _ = step_idle_surface(&mut fz, IdleSurfaceEvent::Presented { now: base, configure_gen: 1 }, force_zero);
    assert_eq!(fz.wake_deadline(false, true, base), Some(base));
    let fz_tick: Vec<_> = step_idle_surface(&mut fz, IdleSurfaceEvent::Tick { now: base }, force_zero).into_iter().collect();
    assert_eq!(fz_tick, vec![IdleSurfaceEffect::RequestRedraw]);
    let fz_raf: Vec<_> = step_idle_surface(&mut fz, IdleSurfaceEvent::BeginRafReclaim { current_gen: 1 }, force_zero).into_iter().collect();
    assert_eq!(fz_raf, vec![IdleSurfaceEffect::ReconfigureNow]);
    let _ = step_idle_surface(&mut fz, IdleSurfaceEvent::Presented { now: base, configure_gen: 3 }, force_zero);
    assert_eq!(fz, IdleSurfaceState::SingleBuffer { configure_gen: 3 });
    assert_eq!(fz.wake_deadline(false, true, base), None);

    // 6. Extreme duration (Duration::MAX) never panics on Instant arithmetic.
    let huge = WebIdleSurfaceConfig { auto_after: Some(Duration::MAX), allow_release: true };
    let mut big = IdleSurfaceState::Cold;
    let _ = step_idle_surface(&mut big, IdleSurfaceEvent::Presented { now: base, configure_gen: 1 }, huge);
    let _ = step_idle_surface(&mut big, IdleSurfaceEvent::Presented { now: base, configure_gen: 1 }, huge);
    assert!(matches!(big, IdleSurfaceState::Armed { .. }));
}

#[test]
fn pending_reclaim_survives_same_gen_non_raf_present_until_begin_raf_reclaim() {
    let base = t0();

    // Under MultiBufferUntimed (e.g. App::web_idle_surface_reconfigure(None) + explicit
    // release_surface_buffers()), a same-generation non-rAF resize microtask Present must NOT
    // discard PendingReclaim before the next actual rAF runs BeginRafReclaim.
    let manual = cfg_manual_only();
    let mut state = IdleSurfaceState::Cold;
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 4 }, manual);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 4 }, manual);
    assert_eq!(state, IdleSurfaceState::MultiBufferUntimed { configure_gen: 4 });

    let rel: Vec<_> = step_idle_surface(&mut state, IdleSurfaceEvent::ReleaseRequested, manual)
        .into_iter()
        .collect();
    assert_eq!(rel, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 4 });

    // Non-rAF resize microtask presents on the same configure_gen (4): PendingReclaim stays intact.
    let mid = step_idle_surface(
        &mut state,
        IdleSurfaceEvent::Presented { now: base + Duration::from_millis(8), configure_gen: 4 },
        manual,
    );
    assert!(mid.is_empty());
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 4 });

    // Next actual rAF executes ReconfigureNow as expected.
    let raf: Vec<_> = step_idle_surface(
        &mut state,
        IdleSurfaceEvent::BeginRafReclaim { current_gen: 4 },
        manual,
    )
    .into_iter()
    .collect();
    assert_eq!(raf, vec![IdleSurfaceEffect::ReconfigureNow]);
    assert_eq!(state, IdleSurfaceState::Cold);

    // If a non-rAF present arrived on a *newer* configure_gen (external reconfigure), it supersedes
    // PendingReclaim and lands cleanly in SingleBuffer { configure_gen: 9 }.
    let mut state2 = IdleSurfaceState::PendingReclaim { configure_gen: 4 };
    let eff = step_idle_surface(
        &mut state2,
        IdleSurfaceEvent::Presented { now: base, configure_gen: 9 },
        manual,
    );
    assert!(eff.is_empty());
    assert_eq!(state2, IdleSurfaceState::SingleBuffer { configure_gen: 9 });
}
