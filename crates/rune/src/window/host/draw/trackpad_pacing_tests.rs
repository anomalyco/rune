//! Deterministic regression tests for macOS trackpad scroll pacing:
//! - 60 Hz & 90 Hz trackpad streams (`wheel_from` + `Live::pulse` scrollbar opacity) against
//!   60 Hz, 120 Hz ProMotion, and 120 Hz Low Power Mode across phase offsets `0..hw_period`.
//! - Asserts 0 duplicate 0-movement presents, 0 `tick_is_fresh` drops, and 0 `Active -> Coasting`
//!   ping-pong transitions during active phased gestures and OS momentum.

use std::time::Duration;

use crate::platform::display_link_machine::{
    ClaimRollback, DisplayLinkCore, LinkEffect, LinkState, Opportunity, tick_is_fresh,
};
use crate::time::Instant;
use crate::window::surface::Presented;
use crate::{Color, Cx, El, Env, GesturePhase, Live, Runtime, ScrollSpec, WheelEvent, col, el};

fn surface_config() -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 800,
        height: 600,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

struct ScrollBarState {
    opacity: Live<f32>,
    thumb: Live<[f32; 4]>,
    offset_y: std::rc::Rc<std::cell::Cell<f32>>,
}

impl Default for ScrollBarState {
    fn default() -> Self {
        Self {
            opacity: Live::new(0.0),
            thumb: Live::new([790.0, 0.0, 6.0, 40.0]),
            offset_y: std::rc::Rc::new(std::cell::Cell::new(0.0)),
        }
    }
}

fn scroll_bar_view(s: &ScrollBarState, _: &mut Cx<ScrollBarState>) -> El {
    let opacity = s.opacity.clone();
    let thumb = s.thumb.clone();
    let offset_y = s.offset_y.clone();
    let rows = col().key("rows").w_full().children((0..200).map(|i| {
        el().key(format!("r-{i}"))
            .w_full()
            .h(24.0)
            .fill(if i % 2 == 0 { Color::WHITE.alpha(0.12) } else { Color::WHITE.alpha(0.18) })
    }));
    let scroll = col()
        .key("scroll")
        .size(400.0, 300.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset(move |pos| {
            // Mirrors `rune-kit::ScrollBar`: pulse scrollbar opacity and snap thumb rect on scroll.
            offset_y.set(pos.offset[1]);
            opacity.pulse(1.0, 0.0, Duration::from_millis(800));
            let frac = if pos.max[1] > 0.0 { pos.offset[1] / pos.max[1] } else { 0.0 };
            thumb.snap([392.0, frac * 240.0, 6.0, 40.0]);
        })
        .child(rows);
    let bar = el()
        .key("thumb")
        .live_rect(&s.thumb)
        .fill(Color::WHITE)
        .live_opacity(s.opacity.smooth_with(crate::Anim::INSTANT).rest_with(rune_motion::Curve::tween(0.18, rune_motion::Easing::EASE_OUT)));
    col().size(400.0, 300.0).child(scroll).child(bar)
}

#[derive(Debug, Default)]
struct PacingStats {
    presents: u32,
    moving_presents: u32,
    duplicate_zero_presents: u32,
    quiet_tick_skips: u32,
    stale_tick_drops: u32,
    coasting_drops_during_gesture: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PacingPolicy {
    /// Pre-fix resting-gesture behavior: no quiet `DisplayTick` skip/unclaim, legacy `hw_period / 4`
    /// coasting and `hw_period / 2` active freshness cutoffs, and coasting whenever `idle` even mid-gesture.
    LegacyCoasting,
    /// Pre-fix active-link behavior (e.g. an active timer/animation keeping `DisplayLink` in `Active`):
    /// every untouched `DisplayTick` acquires and presents a 0-movement duplicate frame, consuming
    /// the vsync slot before the next trackpad `NSEvent` arrives.
    LegacyActive,
    /// Fixed behavior: untouched `DisplayTick` skips 0-movement acquires + unclaims, lead-time
    /// `tick_is_fresh`, and `wheel_gesture_active()` holds `LinkState::Active` until gesture end.
    Fixed,
}

/// Simulates a macOS trackpad gesture + OS momentum stream against a hardware `DisplayLink`
/// across one `(hw_period, low_power_mode, trackpad_interval, phase_offset)` point.
fn simulate_trackpad_fling(
    policy: PacingPolicy,
    hw_period: Duration,
    low_power: bool,
    trackpad_interval: Duration,
    phase_offset: Duration,
    total_deltas: u32,
) -> PacingStats {
    let t0 = crate::time::now();
    let config = surface_config();
    let mut rt = Runtime::new(ScrollBarState::default(), scroll_bar_view, (400.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.pointer_move(200.0, 150.0);
    rt.frame(hw_period.as_secs_f64());

    let mut presented: Option<Presented> = None;
    let _ = Presented::settle_core(&mut presented, rt.core(), &config, false, None, true, false);
    let mut core = DisplayLinkCore::new(hw_period);
    core.set_capped(low_power);
    let frame_work = Duration::from_micros(900);

    // CoreVideo callback state: latest (target, fired_at), consumed flag, and pending wake.
    let mut cv_tick: Option<(Instant, Instant)> = None;
    let mut next_hw_tick: Option<Instant> = None;
    let mut pending_display_tick = false;
    let mut untouched = true;
    let mut last_clock = t0;
    let mut last_presented_offset = 0.0_f64;
    let mut stats = PacingStats::default();

    let apply_effects = |effects: crate::machine::Effects<LinkEffect>, now: Instant, next_hw: &mut Option<Instant>, pending: &mut bool, cv: &mut Option<(Instant, Instant)>| {
        for e in effects {
            match e {
                LinkEffect::StartLink => {
                    // Align hardware vsync grid with `t0 + phase_offset` (at least 1 refresh ahead).
                    let first = t0 + phase_offset + hw_period;
                    *next_hw = Some(first.max(now + hw_period));
                    *pending = false;
                }
                LinkEffect::ResumeActive => {
                    *pending = false;
                }
                LinkEffect::ArmCoast { .. } => {
                    *pending = false;
                }
                LinkEffect::WakeToStop => {
                    *pending = true;
                }
                LinkEffect::StopLink => {
                    *next_hw = None;
                    *cv = None;
                    *pending = false;
                }
            }
        }
    };

    let current_offset = |rt: &Runtime<ScrollBarState>| -> f64 {
        rt.state.offset_y.get() as f64
    };

    let run_frame = |now: Instant,
                         from_display_tick: bool,
                         in_gesture: bool,
                         rt: &mut Runtime<ScrollBarState>,
                         core: &mut DisplayLinkCore,
                         presented: &mut Option<Presented>,
                         cv_tick: &mut Option<(Instant, Instant)>,
                         next_hw_tick: &mut Option<Instant>,
                         pending_display_tick: &mut bool,
                         untouched: &mut bool,
                         last_clock: &mut Instant,
                         last_presented_offset: &mut f64,
                         stats: &mut PacingStats| {
        let was_coasting = !core.paced();
        let start_fx = core.start();
        apply_effects(start_fx, now, next_hw_tick, pending_display_tick, cv_tick);
        *pending_display_tick = false;

        let saved_tick = cv_tick.take();
        let tick = saved_tick.and_then(|(target, fired_at)| {
            let age = now.saturating_duration_since(fired_at);
            let lead = target.saturating_duration_since(now);
            let fresh = match policy {
                PacingPolicy::Fixed => tick_is_fresh(age, lead, core.hw_period(), was_coasting),
                PacingPolicy::LegacyCoasting | PacingPolicy::LegacyActive => {
                    let limit = if was_coasting { core.hw_period() / 4 } else { core.hw_period() / 2 };
                    age <= limit
                }
            };
            if fresh {
                Some(target)
            } else {
                if in_gesture {
                    stats.stale_tick_drops += 1;
                }
                None
            }
        });
        let (opp, rollback): (Opportunity, ClaimRollback) = core.claim_with_rollback(tick, now);
        let Some(_target) = opp.target() else {
            return;
        };

        let quiet_tick = policy == PacingPolicy::Fixed
            && from_display_tick
            && *untouched
            && !rt.core().has_pending_input()
            && !rt.core().stale()
            && !rt.core().live_pending()
            && Presented::has_shown(presented);
        *untouched = true;

        let dt = now.saturating_duration_since(*last_clock).as_secs_f64();
        *last_clock = now;
        let animating = rt.frame(dt);

        if quiet_tick
            && presented.as_ref().is_some_and(|p| p.unchanged_tick_core(rt.core(), &config))
        {
            stats.quiet_tick_skips += 1;
            core.unclaim(rollback);
            if cv_tick.is_none() {
                *cv_tick = saved_tick;
            }
            let keep_active = animating || rt.core().wheel_gesture_active();
            if !keep_active {
                let fx = core.coast();
                apply_effects(fx, now, next_hw_tick, pending_display_tick, cv_tick);
                Presented::mark_valid(presented);
            }
            return;
        }

        // Present path.
        let submitted = now + frame_work;
        core.presented(submitted);
        stats.presents += 1;
        let offset = current_offset(rt);
        if (offset - *last_presented_offset).abs() > 1e-4 {
            stats.moving_presents += 1;
            *last_presented_offset = offset;
        } else if in_gesture {
            stats.duplicate_zero_presents += 1;
        }
        let idle = Presented::settle_core(presented, rt.core(), &config, animating, None, true, false);
        let keep_active = !idle
            || (matches!(policy, PacingPolicy::Fixed | PacingPolicy::LegacyActive)
                && rt.core().wheel_gesture_active());
        if !keep_active {
            if in_gesture {
                stats.coasting_drops_during_gesture += 1;
            }
            let fx = core.coast();
            apply_effects(fx, submitted, next_hw_tick, pending_display_tick, cv_tick);
        }
    };

    // Drive `total_deltas`: first half finger-on-trackpad (`Phased`), second half OS `Momentum`.
    let finger_deltas = total_deltas / 2;
    let mut now = t0 + hw_period;
    for i in 0..total_deltas {
        let ev_at = t0 + hw_period + trackpad_interval * i;
        // Fire any display-link ticks at or before `ev_at`.
        while let Some(tick_at) = next_hw_tick {
            if tick_at > ev_at {
                break;
            }
            // CoreVideo output.hostTime sits 1.5 refreshes ahead of the tick fire time.
            cv_tick = Some((tick_at + hw_period * 3 / 2, tick_at));
            next_hw_tick = Some(tick_at + hw_period);
            if core.paced() {
                pending_display_tick = true;
                run_frame(
                    tick_at,
                    true,
                    i > 0,
                    &mut rt,
                    &mut core,
                    &mut presented,
                    &mut cv_tick,
                    &mut next_hw_tick,
                    &mut pending_display_tick,
                    &mut untouched,
                    &mut last_clock,
                    &mut last_presented_offset,
                    &mut stats,
                );
            } else {
                let fx = core.coast_tick();
                apply_effects(fx, tick_at, &mut next_hw_tick, &mut pending_display_tick, &mut cv_tick);
            }
        }
        now = ev_at;
        if i == finger_deltas {
            // Finger lifted, followed immediately by OS momentum `Began`.
            rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Ended).precise(true));
            rt.wheel_event(WheelEvent::new(0.0, -8.0).at(200.0, 150.0).phase(GesturePhase::Began).precise(true));
        } else {
            let phase = if i == 0 { GesturePhase::Began } else { GesturePhase::Moved };
            rt.wheel_event(WheelEvent::new(0.0, -8.0).at(200.0, 150.0).phase(phase).precise(true));
        }
        core.note_input(now);
        untouched = false;
        run_frame(
            now,
            false,
            true,
            &mut rt,
            &mut core,
            &mut presented,
            &mut cv_tick,
            &mut next_hw_tick,
            &mut pending_display_tick,
            &mut untouched,
            &mut last_clock,
            &mut last_presented_offset,
            &mut stats,
        );
    }

    // End momentum cleanly and drain one more refresh + 250 ms coasting to verify clean stop.
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt.core().wheel_gesture_active(), "Ended momentum must clear wheel_gesture_active");
    let end_until = now + Duration::from_millis(300);
    while let Some(tick_at) = next_hw_tick {
        if tick_at > end_until {
            break;
        }
        cv_tick = Some((tick_at + hw_period * 3 / 2, tick_at));
        next_hw_tick = Some(tick_at + hw_period);
        if core.paced() {
            pending_display_tick = true;
            run_frame(
                tick_at,
                true,
                false,
                &mut rt,
                &mut core,
                &mut presented,
                &mut cv_tick,
                &mut next_hw_tick,
                &mut pending_display_tick,
                &mut untouched,
                &mut last_clock,
                &mut last_presented_offset,
                &mut stats,
            );
        } else {
            let fx = core.coast_tick();
            let mut expired = false;
            for e in fx {
                if e == LinkEffect::WakeToStop {
                    expired = true;
                }
                apply_effects(crate::machine::Effects::one(e), tick_at, &mut next_hw_tick, &mut pending_display_tick, &mut cv_tick);
            }
            if expired {
                let stop_fx = core.stop_if_expired(true);
                apply_effects(stop_fx, tick_at, &mut next_hw_tick, &mut pending_display_tick, &mut cv_tick);
            }
        }
    }
    assert_eq!(core.state(), LinkState::Stopped, "display link must coast cleanly to Stopped after gesture ends");
    stats
}

#[test]
fn trackpad_fling_60hz_120hz_and_lpm_has_zero_duplicate_presents_and_zero_tick_drops() {
    let p60 = Duration::from_nanos(1_000_000_000 / 60);
    let p120 = Duration::from_nanos(1_000_000_000 / 120);
    let tp60 = Duration::from_nanos(1_000_000_000 / 60);
    let tp90 = Duration::from_nanos(1_000_000_000 / 90);

    let mut legacy_active_dup_total = 0u32;
    let mut legacy_coast_total = 0u32;
    let mut legacy_stale_total = 0u32;
    for (display_label, hw_period, low_power) in [
        ("60Hz", p60, false),
        ("120Hz", p120, false),
        ("120Hz-LPM", p120, true),
    ] {
        for (tp_label, tp_interval, deltas) in [("tp60", tp60, 60u32), ("tp90", tp90, 90u32)] {
            let mut bc_stale = 0u32;
            let mut bc_coast = 0u32;
            let mut ba_dup = 0u32;
            for phase_idx in 0..8u32 {
                let phase_offset = hw_period * phase_idx / 8;
                let before_coast = simulate_trackpad_fling(PacingPolicy::LegacyCoasting, hw_period, low_power, tp_interval, phase_offset, deltas);
                bc_stale += before_coast.stale_tick_drops;
                bc_coast += before_coast.coasting_drops_during_gesture;

                let before_active = simulate_trackpad_fling(PacingPolicy::LegacyActive, hw_period, low_power, tp_interval, phase_offset, deltas);
                ba_dup += before_active.duplicate_zero_presents;

                let s = simulate_trackpad_fling(PacingPolicy::Fixed, hw_period, low_power, tp_interval, phase_offset, deltas);
                assert_eq!(
                    s.duplicate_zero_presents, 0,
                    "{display_label}/{tp_label} phase {phase_idx}/8: expected 0 duplicate 0-movement presents, got {s:?}"
                );
                assert_eq!(
                    s.stale_tick_drops, 0,
                    "{display_label}/{tp_label} phase {phase_idx}/8: expected 0 tick_is_fresh drops, got {s:?}"
                );
                assert_eq!(
                    s.coasting_drops_during_gesture, 0,
                    "{display_label}/{tp_label} phase {phase_idx}/8: expected 0 Active->Coasting drops mid-fling, got {s:?}"
                );
                let min_moving = if low_power || hw_period == p60 { 55 } else { deltas - 3 };
                assert!(
                    s.moving_presents >= min_moving,
                    "{display_label}/{tp_label} phase {phase_idx}/8: expected >= {min_moving} moving presents, got {s:?}"
                );
            }
            legacy_active_dup_total += ba_dup;
            legacy_coast_total += bc_coast;
            legacy_stale_total += bc_stale;
        }
    }
    assert!(legacy_active_dup_total > 0, "legacy active-link baseline must reproduce duplicate 0-movement presents");
    assert!(legacy_coast_total > 0, "legacy coasting baseline must reproduce mid-gesture Active->Coasting drops");
    assert!(legacy_stale_total > 0, "legacy baseline must reproduce stale tick_is_fresh drops");
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn pose_only_retained_scroll_skips_quiet_tick_and_invalidates_presented_digest() {
    use crate::present::{
        PopulatedRange, PoseFastPathEffect, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
    };
    use crate::window::host::draw::{quiet_tick_eligible, window_frame_rests};
    use crate::window::surface::{
        FrameDecision, LoopGate, PoseGate, PresentedSurface, TouchKind, decide_frame_path,
    };

    fn retained_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..24).map(|i| {
            el().key(format!("row-{i}"))
                .size(200.0, 28.0)
                .fill(if i % 2 == 0 { Color::WHITE } else { Color::WHITE.alpha(0.5) })
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 640.0), 0.0),
        );
        col()
            .size(320.0, 240.0)
            .child(
                col()
                    .key("scroller")
                    .size(200.0, 160.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .gap(4.0)
                    .children(rows)
                    .retained_layer(spec),
            )
    }

    let mut cfg = surface_config();
    cfg.width = 320;
    cfg.height = 240;
    let surf = PresentedSurface {
        swap: 1,
        has_alpha: false,
        corners: 0.0,
    };

    let mut rt = Runtime::new((), retained_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.set_live_visible(true);
    rt.frame(0.0);

    // 1. Resting base frame at offset D_0 settles a valid `Presented` snapshot.
    let mut presented = None;
    let base_rests = window_frame_rests(false, false, false, surf.swap, true);
    assert!(base_rests);
    let idle = Presented::settle_surface(&mut presented, rt.core(), &cfg, surf, false, None, base_rests, false);
    assert!(idle && Presented::is_valid(&presented) && Presented::has_shown(&presented));

    // Arm the single retained scroll layer on the bridge at base offset D_0.
    let frame0 = rt.present_latest_frame().expect("initial presented frame");
    let (armed, _) = rt
        .core()
        .paint
        .present
        .as_deref()
        .expect("present bridge")
        .plan_arm_single_layer(&frame0, [320, 240], 1, 1)
        .expect("retained scroll layer must be pose-armable");
    assert_eq!(
        rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .expect("present bridge")
            .commit_armed_pose(armed),
        PoseFastPathEffect::None
    );

    // 2. Stage retained pose scroll work on the bridge (`can_pose_only_frame() == Ok(())` while
    //    `!rt.stale() && !rt.has_pending_input() && !rt.live_pending()`): an untouched `DisplayTick`
    //    selecting `FrameDecision::PoseOnly` must NEVER enter `quiet_tick` (which would clobber
    //    `PoseOnly` -> `Full` and disarm the 16-byte GPU pose fast path).
    rt.wheel_event(
        WheelEvent::new(0.0, -32.0)
            .at(80.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
    assert!(!rt.core().stale() && !rt.core().has_pending_input() && !rt.core().live_pending());

    let loop_gate = LoopGate {
        untouched: true,
        ..LoopGate::default()
    };
    let decision = decide_frame_path(
        loop_gate,
        PoseGate {
            touch: TouchKind::Untouched,
            has_active_retained: rt.core().has_active_retained_layers(),
            has_busy_retained: rt.core().has_busy_retained_layers(),
            runtime_allows_pose: rt.core().can_pose_only_frame().is_ok(),
            compositor_draws_own: false,
            srgb_matches: true,
        },
    );
    assert_eq!(decision, FrameDecision::PoseOnly);
    assert!(
        !quiet_tick_eligible(rt.core(), FrameDecision::PoseOnly, true, rt.core().srgb_blend()),
        "untouched DisplayTick must not hijack FrameDecision::PoseOnly into quiet_tick"
    );
    assert!(
        quiet_tick_eligible(rt.core(), FrameDecision::Full, true, rt.core().srgb_blend()),
        "ordinary Full frames remain eligible for quiet_tick"
    );
    assert!(
        quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, rt.core().srgb_blend()),
        "LoopOnly frames remain eligible for quiet_tick"
    );

    // 3. Step that 16-byte GPU pose-only scroll frame to D_1: `rt.instances` stays un-spliced at D_0.
    let plan = rt
        .core_mut()
        .step_retained_pose_only([320, 240], 1, 1)
        .expect("wheel scroll within painted coverage produces PosePlan");
    assert_ne!(plan.projection[1], 0.0, "GPU pose translation shifted away from D_0");
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .expect("present bridge")
        .note_pose_submit_succeeded(plan.encoded_frame_id);

    // Because `rt.instances` is intentionally un-spliced at D_0, the old `presented` snapshot
    // would falsely match `unchanged_tick_surface` if `settle_window_frame` kept or re-recorded D_0!
    assert!(
        presented
            .as_ref()
            .unwrap()
            .unchanged_tick_surface(rt.core(), &cfg, surf),
        "un-spliced rt.instances still carries base D_0 bytes during PoseOnly"
    );

    let pose_plan = Some(plan);
    let pose_rests = window_frame_rests(false, false, false, surf.swap, pose_plan.is_none());
    assert!(!pose_rests, "active pose_plan must exclude PoseOnly frame from resting Presented");
    let settled_idle = Presented::settle_surface(
        &mut presented,
        rt.core(),
        &cfg,
        surf,
        rt.core().retained_present_animating(),
        None,
        pose_rests,
        false,
    );
    assert_eq!(settled_idle, !rt.core().retained_present_animating());
    assert!(
        !Presented::is_valid(&presented) && !Presented::has_shown(&presented),
        "PoseOnly settlement must invalidate Presented so stale D_0 is never cached as shown or valid"
    );
}

#[test]
fn settle_unchanged_core_matches_settle_window_frame_keep_active_and_async_pending_parity() {
    use std::sync::{Arc, mpsc};
    use crate::window::host::draw::{
        UnchangedPacing, evaluate_window_keep_active, settle_unchanged_core,
    };
    use crate::window::surface::PresentedSurface;

    const CLOCKED_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    return rune_sample_srgb(in.uv);
}
"#;

    struct ParityState {
        live: Live<f32>,
        clocked_shader: bool,
    }

    fn parity_view(s: &ParityState, _: &mut Cx<ParityState>) -> El {
        let mut box_el = el()
            .key("box")
            .size(40.0, 40.0)
            .fill(Color::WHITE)
            .live_opacity(&s.live)
            .on_press(|_: &mut ParityState| {});
        if s.clocked_shader {
            box_el = box_el.shader(crate::ElementShader::new(CLOCKED_WGSL).with_clock());
        }
        col().size(200.0, 120.0).child(box_el)
    }

    let cfg = surface_config();
    let surf = PresentedSurface {
        swap: 1,
        has_alpha: false,
        corners: 0.0,
    };

    let fresh_host = || {
        let mut rt = Runtime::new(
            ParityState {
                live: Live::new(1.0),
                clocked_shader: false,
            },
            parity_view,
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.set_live_visible(true);
        rt.frame(0.0);
        let mut presented = None;
        let idle = Presented::settle_surface(&mut presented, rt.core(), &cfg, surf, true, None, true, false);
        assert!(!idle && !Presented::is_valid(&presented) && Presented::has_shown(&presented));
        (rt, presented)
    };

    // 1. Clean idle `quiet_tick` with `!async_pending` coasts to idle and promotes `Presented::mark_valid`.
    {
        let (rt, mut presented) = fresh_host();
        let mut host_idle = false;
        let (action, settled) = settle_unchanged_core(
            &mut presented,
            &mut host_idle,
            rt.core(),
            false,
            false,
            None,
            false,
            false,
            false,
            false,
            surf.swap,
            true,
            false,
            true,
        );
        assert_eq!(action, UnchangedPacing::CoastToIdle);
        assert!(settled && host_idle && Presented::is_valid(&presented));
    }

    // 2. Clean idle `quiet_tick` with `async_pending = true` gates `Presented::mark_valid` and invalidates `Presented`.
    {
        let (rt, mut presented) = fresh_host();
        let mut host_idle = false;
        let (action, settled) = settle_unchanged_core(
            &mut presented,
            &mut host_idle,
            rt.core(),
            false,
            false,
            None,
            false,
            false,
            false,
            true,
            surf.swap,
            true,
            false,
            true,
        );
        assert_eq!(action, UnchangedPacing::CoastToIdle);
        assert!(settled && host_idle);
        assert!(
            !Presented::is_valid(&presented) && !Presented::has_shown(&presented),
            "async_pending must prevent Presented::mark_valid and invalidate Presented"
        );
    }

    // 3. `rt.stale()` (e.g. post-step platform/IME sync dirtying `rt`) must NEVER be stranded:
    //    requests immediate redraw and keeps pacing active on both `quiet_tick` and `!quiet_tick`.
    for quiet_tick in [true, false] {
        let (mut rt, mut presented) = fresh_host();
        Presented::mark_valid(&mut presented);
        rt.update(|_, _| {});
        assert!(rt.core().stale());
        let mut host_idle = true;
        let (action, settled) = settle_unchanged_core(
            &mut presented,
            &mut host_idle,
            rt.core(),
            false,
            false,
            None,
            false,
            false,
            false,
            false,
            surf.swap,
            true,
            false,
            quiet_tick,
        );
        assert_eq!(
            action,
            UnchangedPacing::KeepActive {
                request_immediate_redraw: true
            },
            "quiet_tick={quiet_tick}: stale runtime must keep active and request immediate redraw"
        );
        assert!(!settled && !host_idle && !Presented::is_valid(&presented));
    }

    // 4. `rt.has_pending_input()` -> `KeepActive { request_immediate_redraw: true }`.
    {
        let (mut rt, mut presented) = fresh_host();
        rt.pointer_down(10.0, 10.0);
        rt.pointer_up(10.0, 10.0);
        assert!(rt.core().has_pending_input());
        let mut host_idle = true;
        let (action, _) = settle_unchanged_core(
            &mut presented,
            &mut host_idle,
            rt.core(),
            false,
            false,
            None,
            false,
            false,
            false,
            false,
            surf.swap,
            true,
            false,
            true,
        );
        assert_eq!(
            action,
            UnchangedPacing::KeepActive {
                request_immediate_redraw: true
            }
        );
        assert!(!host_idle);
    }

    // 5. `rt.live_pending()` -> `KeepActive`.
    {
        let (rt, mut presented) = fresh_host();
        rt.state.live.set(0.5);
        assert!(rt.core().live_pending());
        let mut host_idle = true;
        let (action, _) = settle_unchanged_core(
            &mut presented,
            &mut host_idle,
            rt.core(),
            false,
            false,
            None,
            false,
            false,
            false,
            false,
            surf.swap,
            true,
            false,
            true,
        );
        assert_eq!(
            action,
            UnchangedPacing::KeepActive {
                request_immediate_redraw: false
            }
        );
        assert!(!host_idle);
    }

    // 6. `rt.host.window_frame.is_some()` and `rt.host.window_opacity.is_some()` -> `KeepActive`.
    for use_opacity in [false, true] {
        let (mut rt, mut presented) = fresh_host();
        rt.update(|_, tx| {
            if use_opacity {
                tx.set_window_opacity(0.8);
            } else {
                tx.resize_window((300.0, 200.0));
            }
        });
        rt.frame(0.0);
        assert!(!rt.core().stale());
        if use_opacity {
            assert!(rt.core().host.window_opacity.is_some());
        } else {
            assert!(rt.core().host.window_frame.is_some());
        }
        let mut host_idle = true;
        let (action, _) = settle_unchanged_core(
            &mut presented,
            &mut host_idle,
            rt.core(),
            false,
            false,
            None,
            false,
            false,
            false,
            false,
            surf.swap,
            true,
            false,
            true,
        );
        assert_eq!(
            action,
            UnchangedPacing::KeepActive {
                request_immediate_redraw: false
            },
            "use_opacity={use_opacity}"
        );
        assert!(!host_idle);
    }

    // 7. `videos_active()`, `animated_icons()`, `shader_clocks_active()`, and `trace_frames` -> `KeepActive`.
    {
        let (mut rt, mut presented) = fresh_host();
        rt.core_mut().paint.set_videos_active_for_test(true);
        let (idle, keep) = evaluate_window_keep_active(rt.core(), false, false, None, false, false);
        assert!(!idle && keep, "videos_active must keep active");
        rt.core_mut().paint.set_videos_active_for_test(false);

        rt.core_mut().paint.set_animated_icons_for_test(true);
        let (idle, keep) = evaluate_window_keep_active(rt.core(), false, false, None, false, false);
        assert!(!idle && keep, "animated_icons must keep active");
        rt.core_mut().paint.set_animated_icons_for_test(false);

        rt.update(|s, tx| {
            s.clocked_shader = true;
            tx.instant();
        });
        rt.frame(0.0);
        assert!(rt.core().paint.shader_clocks_active());
        let (idle, keep) = evaluate_window_keep_active(rt.core(), false, false, None, false, false);
        assert!(!idle && keep, "shader_clocks_active must keep active");

        rt.update(|s, tx| {
            s.clocked_shader = false;
            tx.instant();
        });
        rt.frame(0.0);
        Presented::mark_valid(&mut presented);
        let mut host_idle = false;
        let (action, _) = settle_unchanged_core(
            &mut presented,
            &mut host_idle,
            rt.core(),
            false,
            false,
            None,
            false,
            true,
            false,
            false,
            surf.swap,
            true,
            false,
            true,
        );
        assert_eq!(
            action,
            UnchangedPacing::KeepActive {
                request_immediate_redraw: false
            },
            "trace_frames must keep active"
        );
        assert!(host_idle && !Presented::is_valid(&presented));
    }

    // 8. `rt.text.async_fallbacks_ready()` (even after `take_live_wake()` clears `live_pending`) -> `KeepActive`.
    {
        let mut rt = Runtime::new(
            (),
            |_: &(), _| {
                col().child(crate::text("probe").font(crate::tok::TextStyle {
                    family: crate::tok::Family::Named("RuneUncachedParityProbe"),
                    ..crate::tok::TextStyle::new(14.0, 400.0)
                }))
            },
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        let (tx, rx) = mpsc::channel();
        rt.set_live_waker(Arc::new(move || {
            tx.send(()).ok();
        }));
        rt.core_mut().enable_async_system_fallbacks();
        rt.frame(0.0);
        rx.recv_timeout(Duration::from_secs(5))
            .expect("async fallback worker wake");
        let _ = rt.core_mut().take_live_wake();
        assert!(!rt.core().live_pending() && rt.core().text.async_fallbacks_ready());
        let mut presented = None;
        let mut host_idle = true;
        let (action, _) = settle_unchanged_core(
            &mut presented,
            &mut host_idle,
            rt.core(),
            false,
            false,
            None,
            false,
            false,
            false,
            false,
            surf.swap,
            true,
            false,
            true,
        );
        assert_eq!(
            action,
            UnchangedPacing::KeepActive {
                request_immediate_redraw: false
            }
        );
        assert!(!host_idle);
    }
}
