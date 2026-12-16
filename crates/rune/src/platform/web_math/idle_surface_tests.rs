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
    let eff = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, cfg);
    assert!(eff.is_empty());
    assert_eq!(state, IdleSurfaceState::SingleBuffer { configure_gen: 1 });
    assert_eq!(state.wake_deadline(false, true, base), None);
    assert_eq!(state.wake_deadline(false, false, base), None);

    // Advancing time, blurring, or explicitly releasing on a single-buffer surface is a pure no-op.
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::Tick { now: base + Duration::from_secs(60) }, cfg).is_empty());
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::WindowBlurred, cfg).is_empty());
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::ReleaseRequested, cfg).is_empty());
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::BeginRafReclaim { current_gen: 1, window_focused: true }, cfg).is_empty());
    assert_eq!(state, IdleSurfaceState::SingleBuffer { configure_gen: 1 });
}

#[test]
fn multi_frame_debounce_and_wake_deadline_quantization() {
    let base = t0();
    let cfg = cfg_auto(3);
    let mut state = IdleSurfaceState::Cold;

    // 1st present -> SingleBuffer.
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, cfg);
    // 2nd present at t+100ms -> Armed { due: t+3.1s, anchor: t+0.1s }.
    let t1 = base + Duration::from_millis(100);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: t1, configure_gen: 1, window_focused: true }, cfg);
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
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: t2, configure_gen: 1, window_focused: true }, cfg);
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
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: t3, configure_gen: 1, window_focused: true }, cfg);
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
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, cfg);
    let t_burst = base + Duration::from_millis(50);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: t_burst, configure_gen: 1, window_focused: true }, cfg);

    // Idle 3s -> Tick emits RequestRedraw and transitions to PendingReclaim { configure_gen: 1, Automatic }.
    let t_due = t_burst + Duration::from_secs(3);
    let tick_eff: Vec<_> = step_idle_surface(&mut state, IdleSurfaceEvent::Tick { now: t_due }, cfg)
        .into_iter()
        .collect();
    assert_eq!(tick_eff, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 1, kind: ReclaimKind::Automatic });
    assert_eq!(state.wake_deadline(false, true, t_due), None);

    // Inside rAF: BeginRafReclaim emits ReconfigureNow and resets to Cold.
    let raf_eff: Vec<_> =
        step_idle_surface(&mut state, IdleSurfaceEvent::BeginRafReclaim { current_gen: 1, window_focused: true }, cfg)
            .into_iter()
            .collect();
    assert_eq!(raf_eff, vec![IdleSurfaceEffect::ReconfigureNow]);
    assert_eq!(state, IdleSurfaceState::Cold);

    // Host reconfigured in place (gen 2) and painted the reclaim frame on gen 2.
    // Critical invariant: 1st present on gen 2 lands in SingleBuffer with ZERO armed timers (no loop!).
    let t_reclaim = t_due + Duration::from_millis(16);
    let _ = step_idle_surface(
        &mut state,
        IdleSurfaceEvent::Presented { now: t_reclaim, configure_gen: 2, window_focused: true },
        cfg,
    );
    assert_eq!(state, IdleSurfaceState::SingleBuffer { configure_gen: 2 });
    assert_eq!(state.wake_deadline(false, true, t_reclaim), None);
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::Tick { now: t_reclaim + Duration::from_secs(30) }, cfg).is_empty());

    // Post-rest single interaction: 10s later user clicks once and 1 frame presents on gen 2.
    // Because that is the 2nd present on gen 2, Chromium allocated a 2nd swap buffer -> re-arms!
    let t_click = t_reclaim + Duration::from_secs(10);
    let _ = step_idle_surface(
        &mut state,
        IdleSurfaceEvent::Presented { now: t_click, configure_gen: 2, window_focused: true },
        cfg,
    );
    assert_eq!(
        state,
        IdleSurfaceState::Armed {
            configure_gen: 2,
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
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 2, kind: ReclaimKind::Automatic });
}

#[test]
fn mid_flight_external_reconfigure_cancels_stale_pending_reclaim() {
    let base = t0();
    let cfg = cfg_auto(3);
    let mut state = IdleSurfaceState::Cold;

    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, cfg);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, cfg);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Tick { now: base + Duration::from_secs(3) }, cfg);
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 1, kind: ReclaimKind::Automatic });

    // Before rAF ran, a resize or surface recovery bumped configure_gen from 1 -> 2.
    let raf_eff = step_idle_surface(&mut state, IdleSurfaceEvent::BeginRafReclaim { current_gen: 2, window_focused: true }, cfg);
    assert!(raf_eff.is_empty());
    assert_eq!(state, IdleSurfaceState::Cold);

    // Presenting directly on a newer configure_gen while Armed also resets to SingleBuffer.
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 2, window_focused: true }, cfg);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 2, window_focused: true }, cfg);
    assert!(matches!(state, IdleSurfaceState::Armed { configure_gen: 2, .. }));
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 5, window_focused: true }, cfg);
    assert_eq!(state, IdleSurfaceState::SingleBuffer { configure_gen: 5 });
}

#[test]
fn blur_manual_release_kill_switch_hide_reset_and_force_zero() {
    let base = t0();

    // 1. WindowBlurred pauses Armed into MultiBufferUnfocused with zero effects and deduplicates repeat blurs.
    let cfg = cfg_auto(3);
    let mut state = IdleSurfaceState::Cold;
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, cfg);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, cfg);
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::WindowBlurred, cfg).is_empty());
    assert_eq!(state, IdleSurfaceState::MultiBufferUnfocused { configure_gen: 1 });
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::WindowBlurred, cfg).is_empty());

    // 2. Manual-only config (App::web_idle_surface_reconfigure(None) or non-Chromium WebGPU):
    // 2nd present -> MultiBufferUntimed (zero timers, blur ignored, explicit ReleaseRequested works).
    let manual = cfg_manual_only();
    let mut state = IdleSurfaceState::Cold;
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 4, window_focused: true }, manual);
    assert_eq!(state, IdleSurfaceState::SingleBuffer { configure_gen: 4 });
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 4, window_focused: true }, manual);
    assert_eq!(state, IdleSurfaceState::MultiBufferUntimed { configure_gen: 4 });
    assert_eq!(state.wake_deadline(false, true, base), None);
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::WindowBlurred, manual).is_empty());
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::Tick { now: base + Duration::from_secs(60) }, manual).is_empty());
    let rel: Vec<_> = step_idle_surface(&mut state, IdleSurfaceEvent::ReleaseRequested, manual).into_iter().collect();
    assert_eq!(rel, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 4, kind: ReclaimKind::Explicit });
    let raf: Vec<_> = step_idle_surface(&mut state, IdleSurfaceEvent::BeginRafReclaim { current_gen: 4, window_focused: true }, manual).into_iter().collect();
    assert_eq!(raf, vec![IdleSurfaceEffect::ReconfigureNow]);
    assert_eq!(state, IdleSurfaceState::Cold);

    // 3. Hard kill-switch (WebIdleSurfaceConfig::DISABLED): everything stays Cold with zero effects.
    let mut killed = IdleSurfaceState::Armed {
        configure_gen: 1,
        due: base,
        anchor: base,
    };
    for ev in [
        IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true },
        IdleSurfaceEvent::Tick { now: base + Duration::from_secs(10) },
        IdleSurfaceEvent::WindowBlurred,
        IdleSurfaceEvent::WindowFocused { now: base },
        IdleSurfaceEvent::ReleaseRequested,
        IdleSurfaceEvent::BeginRafReclaim { current_gen: 1, window_focused: true },
    ] {
        assert!(step_idle_surface(&mut killed, ev, WebIdleSurfaceConfig::DISABLED).is_empty());
        assert_eq!(killed, IdleSurfaceState::Cold);
    }

    // 4. Reset (hide / unconfigure / resize / device loss) clears any state to Cold.
    let mut hidden = IdleSurfaceState::PendingReclaim { configure_gen: 7, kind: ReclaimKind::Automatic };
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
    let _ = step_idle_surface(&mut fz, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, force_zero);
    assert_eq!(fz, IdleSurfaceState::SingleBuffer { configure_gen: 1 });
    assert_eq!(fz.wake_deadline(false, true, base), None);
    let _ = step_idle_surface(&mut fz, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, force_zero);
    assert_eq!(fz.wake_deadline(false, true, base), Some(base));
    let fz_tick: Vec<_> = step_idle_surface(&mut fz, IdleSurfaceEvent::Tick { now: base }, force_zero).into_iter().collect();
    assert_eq!(fz_tick, vec![IdleSurfaceEffect::RequestRedraw]);
    let fz_raf: Vec<_> = step_idle_surface(&mut fz, IdleSurfaceEvent::BeginRafReclaim { current_gen: 1, window_focused: true }, force_zero).into_iter().collect();
    assert_eq!(fz_raf, vec![IdleSurfaceEffect::ReconfigureNow]);
    let _ = step_idle_surface(&mut fz, IdleSurfaceEvent::Presented { now: base, configure_gen: 3, window_focused: true }, force_zero);
    assert_eq!(fz, IdleSurfaceState::SingleBuffer { configure_gen: 3 });
    assert_eq!(fz.wake_deadline(false, true, base), None);

    // 6. Extreme duration (Duration::MAX) never panics on Instant arithmetic.
    let huge = WebIdleSurfaceConfig { auto_after: Some(Duration::MAX), allow_release: true };
    let mut big = IdleSurfaceState::Cold;
    let _ = step_idle_surface(&mut big, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, huge);
    let _ = step_idle_surface(&mut big, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, huge);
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
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 4, window_focused: true }, manual);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 4, window_focused: true }, manual);
    assert_eq!(state, IdleSurfaceState::MultiBufferUntimed { configure_gen: 4 });

    let rel: Vec<_> = step_idle_surface(&mut state, IdleSurfaceEvent::ReleaseRequested, manual)
        .into_iter()
        .collect();
    assert_eq!(rel, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 4, kind: ReclaimKind::Explicit });

    // Non-rAF resize microtask presents on the same configure_gen (4): PendingReclaim stays intact.
    let mid = step_idle_surface(
        &mut state,
        IdleSurfaceEvent::Presented { now: base + Duration::from_millis(8), configure_gen: 4, window_focused: true },
        manual,
    );
    assert!(mid.is_empty());
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 4, kind: ReclaimKind::Explicit });

    // Next actual rAF executes ReconfigureNow as expected.
    let raf: Vec<_> = step_idle_surface(
        &mut state,
        IdleSurfaceEvent::BeginRafReclaim { current_gen: 4, window_focused: true },
        manual,
    )
    .into_iter()
    .collect();
    assert_eq!(raf, vec![IdleSurfaceEffect::ReconfigureNow]);
    assert_eq!(state, IdleSurfaceState::Cold);

    // If a non-rAF present arrived on a *newer* configure_gen (external reconfigure), it supersedes
    // PendingReclaim and lands cleanly in SingleBuffer { configure_gen: 9 }.
    let mut state2 = IdleSurfaceState::PendingReclaim { configure_gen: 4, kind: ReclaimKind::Explicit };
    let eff = step_idle_surface(
        &mut state2,
        IdleSurfaceEvent::Presented { now: base, configure_gen: 9, window_focused: true },
        manual,
    );
    assert!(eff.is_empty());
    assert_eq!(state2, IdleSurfaceState::SingleBuffer { configure_gen: 9 });
}

#[test]
fn window_blur_on_armed_visible_surface_pauses_without_redraw_and_refocus_rearms() {
    let base = t0();
    let cfg = cfg_auto(3);
    let mut state = IdleSurfaceState::Cold;

    // 1. Two focused presents arm automatic reclaim; blur pauses without RequestRedraw.
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, cfg);
    let t1 = base + Duration::from_millis(50);
    let _ = step_idle_surface(&mut state, IdleSurfaceEvent::Presented { now: t1, configure_gen: 1, window_focused: true }, cfg);
    assert!(matches!(state, IdleSurfaceState::Armed { configure_gen: 1, .. }));

    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::WindowBlurred, cfg).is_empty());
    assert_eq!(state, IdleSurfaceState::MultiBufferUnfocused { configure_gen: 1 });
    assert_eq!(state.wake_deadline(false, true, t1), None);
    assert_eq!(state.wake_deadline(false, false, t1), None);

    // 2. Ticks and unfocused same-gen presents while blurred keep zero timers and emit no redraw.
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::Tick { now: t1 + Duration::from_secs(30) }, cfg).is_empty());
    let _ = step_idle_surface(
        &mut state,
        IdleSurfaceEvent::Presented { now: t1 + Duration::from_secs(31), configure_gen: 1, window_focused: false },
        cfg,
    );
    assert_eq!(state, IdleSurfaceState::MultiBufferUnfocused { configure_gen: 1 });

    // 3. Refocusing re-arms fresh due/anchor without requesting an immediate redraw.
    let t_refocus = t1 + Duration::from_secs(40);
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::WindowFocused { now: t_refocus }, cfg).is_empty());
    assert_eq!(
        state,
        IdleSurfaceState::Armed {
            configure_gen: 1,
            due: t_refocus + Duration::from_secs(3),
            anchor: t_refocus,
        }
    );

    // 4. Presenting twice while unfocused lands directly in MultiBufferUnfocused (never Armed).
    let mut unfocused = IdleSurfaceState::Cold;
    let _ = step_idle_surface(&mut unfocused, IdleSurfaceEvent::Presented { now: base, configure_gen: 2, window_focused: false }, cfg);
    assert_eq!(unfocused, IdleSurfaceState::SingleBuffer { configure_gen: 2 });
    let _ = step_idle_surface(&mut unfocused, IdleSurfaceEvent::Presented { now: t1, configure_gen: 2, window_focused: false }, cfg);
    assert_eq!(unfocused, IdleSurfaceState::MultiBufferUnfocused { configure_gen: 2 });
    assert!(step_idle_surface(&mut unfocused, IdleSurfaceEvent::WindowFocused { now: t_refocus }, cfg).is_empty());
    assert_eq!(
        unfocused,
        IdleSurfaceState::Armed {
            configure_gen: 2,
            due: t_refocus + Duration::from_secs(3),
            anchor: t_refocus,
        }
    );

    // 5. Blurring while Armed after automatic reclaim was turned off falls back to MultiBufferUntimed.
    assert!(step_idle_surface(&mut unfocused, IdleSurfaceEvent::WindowBlurred, cfg_manual_only()).is_empty());
    assert_eq!(unfocused, IdleSurfaceState::MultiBufferUntimed { configure_gen: 2 });
}

#[test]
fn pending_automatic_reclaim_defers_if_window_blurs_before_or_at_raf() {
    let base = t0();
    let cfg = cfg_auto(3);
    let t_due = base + Duration::from_secs(3);

    // 1. Blur before rAF cancels PendingReclaim(Automatic) into MultiBufferUnfocused with zero effects.
    let mut before_raf = IdleSurfaceState::Cold;
    let _ = step_idle_surface(&mut before_raf, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, cfg);
    let _ = step_idle_surface(&mut before_raf, IdleSurfaceEvent::Presented { now: base, configure_gen: 1, window_focused: true }, cfg);
    let eff: Vec<_> = step_idle_surface(&mut before_raf, IdleSurfaceEvent::Tick { now: t_due }, cfg).into_iter().collect();
    assert_eq!(eff, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(before_raf, IdleSurfaceState::PendingReclaim { configure_gen: 1, kind: ReclaimKind::Automatic });
    assert!(step_idle_surface(&mut before_raf, IdleSurfaceEvent::WindowBlurred, cfg).is_empty());
    assert_eq!(before_raf, IdleSurfaceState::MultiBufferUnfocused { configure_gen: 1 });
    assert!(step_idle_surface(&mut before_raf, IdleSurfaceEvent::BeginRafReclaim { current_gen: 1, window_focused: false }, cfg).is_empty());
    assert_eq!(before_raf, IdleSurfaceState::MultiBufferUnfocused { configure_gen: 1 });

    // 2. Blur arriving right at rAF (before DOM focus event) defers PendingReclaim(Automatic).
    let mut at_raf = IdleSurfaceState::PendingReclaim { configure_gen: 1, kind: ReclaimKind::Automatic };
    assert!(step_idle_surface(&mut at_raf, IdleSurfaceEvent::BeginRafReclaim { current_gen: 1, window_focused: false }, cfg).is_empty());
    assert_eq!(at_raf, IdleSurfaceState::MultiBufferUnfocused { configure_gen: 1 });
    let t_focus = t_due + Duration::from_secs(2);
    assert!(step_idle_surface(&mut at_raf, IdleSurfaceEvent::WindowFocused { now: t_focus }, cfg).is_empty());
    assert_eq!(
        at_raf,
        IdleSurfaceState::Armed { configure_gen: 1, due: t_focus + Duration::from_secs(3), anchor: t_focus }
    );

    // 3. Stale generation while unfocused still resets to Cold instead of retaining the old gen.
    let mut stale = IdleSurfaceState::PendingReclaim { configure_gen: 1, kind: ReclaimKind::Automatic };
    assert!(step_idle_surface(&mut stale, IdleSurfaceEvent::BeginRafReclaim { current_gen: 2, window_focused: false }, cfg).is_empty());
    assert_eq!(stale, IdleSurfaceState::Cold);

    // 4. Deferring at rAF when automatic reclaim is disabled lands in MultiBufferUntimed.
    let mut untimed = IdleSurfaceState::PendingReclaim { configure_gen: 5, kind: ReclaimKind::Automatic };
    assert!(step_idle_surface(&mut untimed, IdleSurfaceEvent::BeginRafReclaim { current_gen: 5, window_focused: false }, cfg_manual_only()).is_empty());
    assert_eq!(untimed, IdleSurfaceState::MultiBufferUntimed { configure_gen: 5 });
}

#[test]
fn explicit_release_surface_buffers_executes_even_while_unfocused() {
    let base = t0();
    let cfg = cfg_auto(3);

    // 1. From MultiBufferUnfocused: ReleaseRequested queues Explicit, survives WindowBlurred, runs at rAF.
    let mut state = IdleSurfaceState::MultiBufferUnfocused { configure_gen: 2 };
    let rel: Vec<_> = step_idle_surface(&mut state, IdleSurfaceEvent::ReleaseRequested, cfg).into_iter().collect();
    assert_eq!(rel, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 2, kind: ReclaimKind::Explicit });
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::WindowBlurred, cfg).is_empty());
    assert!(step_idle_surface(&mut state, IdleSurfaceEvent::ReleaseRequested, cfg).is_empty());
    assert_eq!(state, IdleSurfaceState::PendingReclaim { configure_gen: 2, kind: ReclaimKind::Explicit });
    let raf: Vec<_> = step_idle_surface(&mut state, IdleSurfaceEvent::BeginRafReclaim { current_gen: 2, window_focused: false }, cfg).into_iter().collect();
    assert_eq!(raf, vec![IdleSurfaceEffect::ReconfigureNow]);
    assert_eq!(state, IdleSurfaceState::Cold);

    // 2. From PendingReclaim(Automatic): ReleaseRequested upgrades to Explicit and survives blur.
    let mut upgraded = IdleSurfaceState::PendingReclaim { configure_gen: 3, kind: ReclaimKind::Automatic };
    let up: Vec<_> = step_idle_surface(&mut upgraded, IdleSurfaceEvent::ReleaseRequested, cfg).into_iter().collect();
    assert_eq!(up, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(upgraded, IdleSurfaceState::PendingReclaim { configure_gen: 3, kind: ReclaimKind::Explicit });
    assert!(step_idle_surface(&mut upgraded, IdleSurfaceEvent::WindowBlurred, cfg).is_empty());
    let raf2: Vec<_> = step_idle_surface(&mut upgraded, IdleSurfaceEvent::BeginRafReclaim { current_gen: 3, window_focused: false }, cfg).into_iter().collect();
    assert_eq!(raf2, vec![IdleSurfaceEffect::ReconfigureNow]);
    assert_eq!(upgraded, IdleSurfaceState::Cold);

    // 3. From Armed: ReleaseRequested promotes to Explicit and runs even if blurred before rAF.
    let mut armed = IdleSurfaceState::Armed { configure_gen: 4, due: base + Duration::from_secs(3), anchor: base };
    let rel3: Vec<_> = step_idle_surface(&mut armed, IdleSurfaceEvent::ReleaseRequested, cfg).into_iter().collect();
    assert_eq!(rel3, vec![IdleSurfaceEffect::RequestRedraw]);
    assert_eq!(armed, IdleSurfaceState::PendingReclaim { configure_gen: 4, kind: ReclaimKind::Explicit });
    assert!(step_idle_surface(&mut armed, IdleSurfaceEvent::WindowBlurred, cfg).is_empty());
    let raf3: Vec<_> = step_idle_surface(&mut armed, IdleSurfaceEvent::BeginRafReclaim { current_gen: 4, window_focused: false }, cfg).into_iter().collect();
    assert_eq!(raf3, vec![IdleSurfaceEffect::ReconfigureNow]);
    assert_eq!(armed, IdleSurfaceState::Cold);
}
