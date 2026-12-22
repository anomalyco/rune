use super::quiet_app::quiet_gate_runtime_eligible;
use super::{
    UnchangedPacing, desktop_quiet_redraw_eligible, quiet_step_passive_shape_mode,
    quiet_tick_eligible, settle_unchanged_core, stamp_unchanged_report,
};

#[test]
fn quiet_tick_declines_active_scroll_coasting_without_scroll_slots_and_re_admits_at_rest() {
    use crate::window::surface::FrameDecision;
    use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, WheelEvent, col, el};

    // Scrollport with `on_scroll_offset` declines `cycles.scrolls` recording, matching
    // virtualized / observer-driven scrollports that cannot step via `loop_step`.
    fn scroll_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..40).map(|i| {
            el().key(format!("row-{i}"))
                .size(240.0, 32.0)
                .fill(if i % 2 == 0 {
                    Color::WHITE
                } else {
                    Color::WHITE.alpha(0.5)
                })
        });
        col().size(240.0, 160.0).child(
            col()
                .key("list")
                .size(240.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_scroll_offset(|_| {})
                .gap(4.0)
                .children(rows),
        )
    }

    let mut rt = Runtime::new((), scroll_view, (240.0, 160.0), Env::new(true, 1.0));
    rt.set_live_visible(true);
    rt.frame(0.0);
    let srgb = rt.core().srgb_blend();
    assert!(
        quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, srgb)
            && quiet_gate_runtime_eligible(rt.core()),
        "resting scrollport must remain eligible for Gate::QuietTimer"
    );

    // 1. Notched wheel ease (`WheelEase` + `AnimSource::SCROLL`): both untouched pacing ticks
    //    (`quiet_tick_eligible`) and timer-origin ticks (`quiet_gate_runtime_eligible`) must
    //    decline `Gate::QuietTimer`.
    rt.wheel_event(WheelEvent::new(0.0, -48.0).at(120.0, 80.0).notch(true));
    rt.frame(1.0 / 120.0);
    assert!(
        rt.core().has_active_scroll_coast(),
        "notched wheel ease must report active scroll coasting mid-glide"
    );
    assert!(
        !quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, srgb),
        "active WheelEase coasting must decline Gate::QuietTimer on LoopOnly ticks"
    );
    assert!(
        !quiet_tick_eligible(rt.core(), FrameDecision::Full, true, srgb),
        "active WheelEase coasting must decline Gate::QuietTimer on Full ticks"
    );
    assert!(
        !quiet_gate_runtime_eligible(rt.core()),
        "active WheelEase coasting must decline timer-origin Gate::QuietTimer"
    );

    // Settle the wheel ease to rest -> both gates re-admit cleanly.
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(!rt.core().has_active_scroll_coast());
    assert!(
        quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, srgb)
            && quiet_gate_runtime_eligible(rt.core()),
        "settled scrollport must re-admit Gate::QuietTimer after WheelEase finishes"
    );

    // 2. Momentum fling (`ScrollMode::Momentum` + `AnimSource::SCROLL`): must likewise
    //    decline both `quiet_tick_eligible` and `quiet_gate_runtime_eligible` while coasting.
    rt.update(|_, tx| tx.fling("list", [0.0, -900.0]));
    rt.frame(1.0 / 120.0);
    assert!(
        rt.core().has_active_scroll_coast(),
        "active fling momentum must report active scroll coasting"
    );
    assert!(
        !quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, srgb),
        "active Momentum coasting must decline Gate::QuietTimer"
    );
    assert!(
        !quiet_tick_eligible(rt.core(), FrameDecision::Full, true, srgb),
        "active Momentum coasting must decline Gate::QuietTimer on Full ticks"
    );
    assert!(
        !quiet_gate_runtime_eligible(rt.core()),
        "active Momentum coasting must decline timer-origin Gate::QuietTimer"
    );

    for _ in 0..240 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(!rt.core().has_active_scroll_coast());
    assert!(
        quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, srgb)
            && quiet_gate_runtime_eligible(rt.core()),
        "settled scrollport must re-admit Gate::QuietTimer after Momentum finishes"
    );
}

#[test]
fn desktop_quiet_redraw_admits_resting_non_expose_and_rejects_expose_or_unshown() {
    assert!(
        desktop_quiet_redraw_eligible(true, true, true, true, false),
        "requested resting Windows/Wayland redraw with shown frame must admit Gate::QuietTimer"
    );
    assert!(
        !desktop_quiet_redraw_eligible(true, true, true, true, true),
        "unsolicited OS/Wayland configure redraw (Redraw::Idle) must always draw and commit"
    );
    assert!(
        !desktop_quiet_redraw_eligible(true, true, false, true, false),
        "unshown / invalidated surface must draw and present"
    );
    assert!(
        !desktop_quiet_redraw_eligible(true, true, true, false, false),
        "OS expose, Win32 repaint_owed, or X11 must never skip native present"
    );
    assert!(
        !desktop_quiet_redraw_eligible(true, false, true, true, false),
        "covered window must not enter desktop quiet redraw"
    );
    assert!(
        !desktop_quiet_redraw_eligible(false, true, true, true, false),
        "macOS/mobile display-link path is handled separately"
    );
}

#[test]
fn virtual_fill_offscreen_batch_matches_presented_visible_digest_without_drawable() {
    use std::borrow::Cow;
    use crate::window::surface::{FrameDecision, Presented, PresentedSurface};
    use crate::{Color, Env, GrowthSpec, Runtime, ScrollSpec, VirtualFill, col, el};

    let keys: Vec<String> = (0..100).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(
        keys,
        |keys: &Vec<String>, _| {
            let list = col()
                .key("rows")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_fill(VirtualFill::Budgeted)
                .virtual_rows(
                    keys.len(),
                    1.0,
                    |k: &Vec<String>, i| Cow::Borrowed(k[i].as_str()),
                    |_: &Vec<String>, i| el().w_full().h(1.0).fill(if i % 2 == 0 { Color::WHITE } else { Color::BLACK }),
                );
            col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list)
        },
        (640.0, 20.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    assert!(rt.frame(1.0 / 60.0), "Frame 1 schedules follow-up VIRTUAL_FILL");
    let srgb = rt.core().srgb_blend();
    assert!(quiet_tick_eligible(rt.core(), FrameDecision::Full, true, srgb));

    let cfg = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 640,
        height: 20,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 1,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let surf = PresentedSurface { swap: 1, has_alpha: false, corners: 0.0 };
    let mut presented = None;
    Presented::settle_with_policy(&mut presented, rt.core(), &cfg, surf, true, None, true, false, true);
    let len_f1 = rt.core().instances.len();

    // Frame 2 mounts clipped off-screen overscan rows with uniform estimated height:
    // non-virtual_fill checks stay strict, while sole virtual_fill settles unchanged without nextDrawable().
    rt.frame(1.0 / 60.0);
    assert!(rt.core().instances.len() > len_f1, "virtual_fill batch must mount offscreen rows");
    assert!(
        !presented.as_ref().unwrap().unchanged_tick_surface(rt.core(), &cfg, surf),
        "non-virtual_fill tick must require full exact instance equality",
    );
    assert!(
        presented.as_ref().unwrap().unchanged_tick_surface_with(rt.core(), &cfg, surf, true),
        "purely off-screen sole virtual_fill batch must settle unchanged without nextDrawable()",
    );

    // Scrolling changes visible rows -> must immediately report changed and draw.
    rt.wheel(100.0, 10.0, -5.0);
    rt.frame(1.0 / 60.0);
    assert!(
        !presented.as_ref().unwrap().unchanged_tick_surface_with(rt.core(), &cfg, surf, true),
        "visible scroll change must fail unchanged check and acquire drawable",
    );
}

#[test]
fn quiet_step_passive_shape_mode_uses_live_only_when_draw_is_guaranteed() {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::el::PassiveShapeMode;
    use crate::{Color, Env, LiveShape, Runtime, Shape, col, el};

    #[derive(Clone)]
    struct St {
        ls: LiveShape,
        passive_rev: Rc<Cell<u64>>,
    }

    let ls = LiveShape::new(Shape::new().rect([0.0, 0.0, 12.0, 12.0], Color::WHITE));
    let passive_rev = Rc::new(Cell::new(0u64));
    let mut rt = Runtime::new(
        St { ls: ls.clone(), passive_rev: Rc::clone(&passive_rev) },
        |s: &St, _| {
            let rev = Rc::clone(&s.passive_rev);
            let r = Rc::clone(&rev);
            col()
                .size(40.0, 40.0)
                .child(el().size(40.0, 20.0).live_shape(&s.ls))
                .child(el().size(40.0, 20.0).shape_with_rev(rev, move |_, _, sh| {
                    sh.rect([0.0, 0.0, 8.0 + r.get() as f32 * 4.0, 20.0], Color::WHITE)
                }))
        },
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    assert_eq!(
        quiet_step_passive_shape_mode(rt.core(), false),
        PassiveShapeMode::Hold,
        "resting quiet step must hold passive shapes"
    );

    // Speculative conditions (dirty passive/active shape, repaint_pending) can still step to an
    // unchanged frame and must keep `PassiveShapeMode::Hold`.
    passive_rev.set(1);
    assert!(ls.update(|sh| sh.rect([0.0, 0.0, 24.0, 12.0], Color::WHITE)));
    rt.core_mut().paint.repaint_pending = true;
    assert_eq!(
        quiet_step_passive_shape_mode(rt.core(), false),
        PassiveShapeMode::Hold,
        "dirty active/passive shapes and repaint_pending must stay in Hold mode"
    );
    rt.core_mut().paint.repaint_pending = false;

    assert_eq!(
        quiet_step_passive_shape_mode(rt.core(), true),
        PassiveShapeMode::Live,
        "opaque_due guarantees draw and must step in Live mode"
    );
    rt.core_mut().paint.has_compositor_markers = true;
    assert_eq!(
        quiet_step_passive_shape_mode(rt.core(), false),
        PassiveShapeMode::Live,
        "compositor markers guarantee draw and must step in Live mode"
    );
}

#[test]
fn stamp_unchanged_report_records_exec_path_pacing_code_and_paint_passes() {
    use std::cell::RefCell;
    use std::rc::Rc;
    use crate::frame::encoded::FrameReports;
    use crate::frame::stage::{FrameExecPath, FramePacingCode};
    use crate::{Color, Env, FrameEncoded, FrameOutcome, Runtime, col, el};

    let mut rt = Runtime::new(
        (),
        |_: &(), _| col().size(120.0, 80.0).child(el().key("box").size(40.0, 40.0).fill(Color::WHITE)),
        (120.0, 80.0),
        Env::new(true, 1.0),
    );
    let log: Rc<RefCell<Vec<FrameEncoded>>> = Rc::default();
    let sink = Rc::clone(&log);
    let mut reports = FrameReports::new(
        Some(Box::new(move |f: &FrameEncoded| sink.borrow_mut().push(f.clone()))),
        Some("main"),
    );

    rt.frame(0.0);
    assert_eq!(rt.core().last_frame_exec_path(), FrameExecPath::Commit);
    assert_eq!(rt.core().last_frame_paint_passes(), 1);
    stamp_unchanged_report(&mut reports, false, false, rt.core(), FramePacingCode::UnpacedAuth);
    reports.unchanged(None);

    rt.frame(1.0 / 60.0);
    let idle_path = rt.core().last_frame_exec_path();
    assert_ne!(idle_path, FrameExecPath::Unknown);
    assert_eq!(rt.core().last_frame_paint_passes(), 0);
    stamp_unchanged_report(&mut reports, false, false, rt.core(), FramePacingCode::UnpacedDeferred);
    reports.unchanged(None);

    stamp_unchanged_report(&mut reports, false, true, rt.core(), FramePacingCode::UnpacedAuth);
    reports.unchanged(None);
    stamp_unchanged_report(&mut reports, true, false, rt.core(), FramePacingCode::UnpacedAuth);
    reports.unchanged(None);

    let log = log.borrow();
    let got: Vec<_> = log
        .iter()
        .map(|f| (f.outcome(), f.exec_path(), f.pacing_code(), f.paint_passes()))
        .collect();
    assert_eq!(
        got,
        vec![
            (FrameOutcome::Unchanged, FrameExecPath::Commit, FramePacingCode::UnpacedAuth, 1),
            (FrameOutcome::Unchanged, idle_path, FramePacingCode::UnpacedDeferred, 0),
            (FrameOutcome::Unchanged, FrameExecPath::LoopOnly, FramePacingCode::UnpacedAuth, 0),
            (FrameOutcome::Unchanged, FrameExecPath::PoseOnly, FramePacingCode::UnpacedAuth, 0),
        ]
    );
}

#[test]
fn settle_unchanged_core_preserves_valid_on_resting_hold_and_promotes_shown_on_stop_quiet() {
    use crate::window::surface::{Presented, PresentedSurface};
    use crate::{Color, Env, Runtime, col, el};

    let mut rt = Runtime::new(
        (),
        |_: &(), _| col().size(100.0, 100.0).child(el().key("b").size(20.0, 20.0).fill(Color::WHITE)),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    rt.frame(0.0);
    let cfg = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 100,
        height: 100,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let surf = PresentedSurface { swap: 1, has_alpha: false, corners: 0.0 };

    // Resting gesture hold (`idle && rests && !composed`) preserves `Presented::valid`.
    let mut presented = None;
    assert!(Presented::settle_with_policy(&mut presented, rt.core(), &cfg, surf, false, None, true, false, true));
    assert!(Presented::is_valid(&presented));
    let mut idle = true;
    let (action, settled) = settle_unchanged_core(
        &mut presented, &mut idle, rt.core(), false, false, None, true, false, false, false, 1, true, false, true,
    );
    assert_eq!(action, UnchangedPacing::KeepActive { request_immediate_redraw: false });
    assert!(!settled && idle && Presented::is_valid(&presented));

    // Active (non-idle) keep-active clears `valid` while retaining `shown`.
    let (action, _) = settle_unchanged_core(
        &mut presented, &mut idle, rt.core(), true, false, None, false, false, false, false, 1, true, false, true,
    );
    assert_eq!(action, UnchangedPacing::KeepActive { request_immediate_redraw: false });
    assert!(!idle && !Presented::is_valid(&presented) && Presented::has_shown(&presented));

    // Post-step `StopQuiet` (`quiet_tick = false`) on a resting shown frame promotes `valid` back.
    let (action, _) = settle_unchanged_core(
        &mut presented, &mut idle, rt.core(), false, false, None, false, false, false, false, 1, true, false, false,
    );
    assert_eq!(action, UnchangedPacing::StopQuiet);
    assert!(idle && Presented::is_valid(&presented));

    // Non-resting (`async_pending`) or `stale` keep-active still clears `valid`.
    let _ = settle_unchanged_core(
        &mut presented, &mut idle, rt.core(), false, false, None, true, false, false, true, 1, true, false, true,
    );
    assert!(!Presented::is_valid(&presented));
    Presented::mark_valid(&mut presented);
    rt.invalidate();
    let (action, _) = settle_unchanged_core(
        &mut presented, &mut idle, rt.core(), false, false, None, false, false, false, false, 1, true, false, false,
    );
    assert_eq!(action, UnchangedPacing::KeepActive { request_immediate_redraw: true });
    assert!(!Presented::is_valid(&presented));

    // `Presented::mark_valid` leaves `None` and invalidated (`shown == false`) entries untouched.
    let mut empty: Option<Presented> = None;
    Presented::mark_valid(&mut empty);
    assert!(empty.is_none() && !Presented::is_valid(&empty));
    Presented::invalidate(&mut presented);
    assert!(!Presented::has_shown(&presented));
    Presented::mark_valid(&mut presented);
    assert!(!Presented::is_valid(&presented) && !Presented::has_shown(&presented));
}

#[test]
fn quiet_tick_wake_admitted_and_idle_tick_skip_fail_closed_for_opacity() {
    use super::settle_pace::idle_gesture_tick_allows_skip;
    use super::quiet_tick_wake_admitted;
    use crate::window::surface::FrameDecision;
    use crate::{Color, Env, Runtime, col, el};

    // No wake source admits `quiet_tick` on its own.
    assert!(!quiet_tick_wake_admitted(false, false, false, false, false, true, false));

    // Active/pending opacity admits `quiet_tick` even off `DisplayTick` and off desktop-quiet
    // platforms (e.g. macOS first fade tick), failing closed on async pipelines, expose, or X11.
    assert!(quiet_tick_wake_admitted(false, false, false, true, false, true, false));
    assert!(!quiet_tick_wake_admitted(false, false, false, true, true, true, false));
    assert!(!quiet_tick_wake_admitted(false, false, false, true, false, false, false));
    assert!(!quiet_tick_wake_admitted(false, false, false, true, false, true, true));

    // Existing display-tick, desktop-quiet, and sole virtual-fill clauses stay unchanged.
    assert!(quiet_tick_wake_admitted(true, false, false, false, true, true, true));
    assert!(!quiet_tick_wake_admitted(true, false, false, false, false, false, false));
    assert!(quiet_tick_wake_admitted(false, true, false, false, false, false, true));
    assert!(!quiet_tick_wake_admitted(false, true, false, false, true, true, false));
    assert!(quiet_tick_wake_admitted(false, false, true, false, true, true, false));
    assert!(!quiet_tick_wake_admitted(false, false, true, false, false, false, false));
    assert!(!quiet_tick_wake_admitted(false, false, true, false, false, true, true));

    // Armed-pose / compositor idle `DisplayTick` must not skip while opacity is moving or pending.
    assert!(idle_gesture_tick_allows_skip(true, false, false));
    assert!(!idle_gesture_tick_allows_skip(true, true, false));
    assert!(!idle_gesture_tick_allows_skip(true, false, true));
    assert!(!idle_gesture_tick_allows_skip(true, true, true));
    assert!(!idle_gesture_tick_allows_skip(false, false, false));

    // `PoseOnly` and `host_ready = false` (e.g. `!Presented::has_shown`) stay off `quiet_tick`.
    let mut rt = Runtime::new(
        (),
        |_: &(), _| col().size(80.0, 40.0).child(el().size(20.0, 20.0).fill(Color::WHITE)),
        (80.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    rt.frame(0.0);
    let srgb = rt.core().srgb_blend();
    assert!(!quiet_tick_eligible(rt.core(), FrameDecision::PoseOnly, true, srgb));
    assert!(!quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, false, srgb));
    assert!(quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, srgb));
}

#[test]
fn loop_step_with_timer_poll_keeps_noop_timers_in_place_and_falls_back_on_work() {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    use crate::frame::clock::FrameClock;
    use crate::window::DriverBridge;
    use crate::window::host::app::{WindowApp, test_app};
    use crate::{Color, Cx, Cycle, El, Env, ManualClock, Runtime, Tx, WakeKey, col, el};

    const STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];

    #[derive(Clone)]
    struct Counters {
        polls: Rc<Cell<u32>>,
        views: Rc<Cell<u32>>,
        value: Rc<Cell<u32>>,
        // 0: re-arm 50 ms no-op, 1: mutate + return true, 2: queue key (false),
        // 3: immediate wake_after(ZERO) (false), 4: one-shot no-op (no wake),
        // 5: re-arm 20 ms no-op (stepped cycle), 6: toggle animated_images_paused (false),
        // 7: request_poll once then switch to 0 (false), 8: instant + 50 ms (false),
        // 9: settle + 50 ms (false), 10: open_url_then (false).
        mode: Rc<Cell<u8>>,
        fps: f32,
    }

    fn view(s: &Counters, _: &mut Cx<Counters>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .size(200.0, 80.0)
            .child(
                el().size(16.0 + s.value.get() as f32, 16.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: STOPS,
                        still: 0.5,
                        fps: s.fps,
                    }),
            )
    }

    fn poll(s: &mut Counters, _: f64, tx: &mut Tx) -> bool {
        s.polls.set(s.polls.get() + 1);
        match s.mode.get() {
            1 => {
                s.value.set(s.value.get() + 1);
                tx.wake_after(Duration::from_millis(50));
                true
            }
            2 => {
                tx.send_key(crate::KeyEvent { key: crate::Key::Tab, mods: crate::Mods::default() });
                false
            }
            3 => {
                tx.wake_after(Duration::ZERO);
                false
            }
            4 => false,
            5 => {
                tx.wake_after(Duration::from_millis(20));
                false
            }
            6 => {
                tx.set_animated_images_paused(true);
                tx.wake_after(Duration::from_millis(50));
                false
            }
            7 => {
                s.mode.set(0);
                tx.request_poll();
                false
            }
            8 => {
                tx.instant();
                tx.wake_after(Duration::from_millis(50));
                false
            }
            9 => {
                tx.settle();
                tx.wake_after(Duration::from_millis(50));
                false
            }
            10 => {
                tx.open_url_then("https://example.com/docs", |_: &mut Counters, _, _| {})
                    .expect("valid https url");
                false
            }
            _ => {
                tx.wake_after(Duration::from_millis(50));
                false
            }
        }
    }

    let make = |fps: f32, initial_mode: u8| -> (crate::time::Instant, FrameClock, Box<dyn WindowApp>, Counters) {
        let start = crate::time::now();
        let clock = FrameClock::new(start);
        let state = Counters {
            polls: Rc::new(Cell::new(0)),
            views: Rc::new(Cell::new(0)),
            value: Rc::new(Cell::new(0)),
            mode: Rc::new(Cell::new(initial_mode)),
            fps,
        };
        let mut rt = Runtime::new(state.clone(), view, (200.0, 80.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_live_visible(true);
        rt.wall_start = Some(start);
        rt.frame.set_test_clock(ManualClock::new(60.0));
        rt.poll = Some(poll);
        assert_eq!(rt.frame(0.0), fps == Cycle::DISPLAY_RATE);
        (start, clock, test_app(rt, None, None), state)
    };

    // (a) Repeating and one-shot non-committing app timers keep `loop_step` in place.
    let (start, mut clock, mut app, c) = make(Cycle::DISPLAY_RATE, 0);
    assert_eq!(c.polls.get(), 1);
    assert_eq!(app.rt().internal_poll_wake_deadline(), None);
    assert!(
        app.rt().pointer.hover_dirty && app.rt().pointer.pos.is_none(),
        "frame 0 without active interaction leaves initial hover_dirty set",
    );
    let before = (c.views.get(), app.rt().stats.commits, app.rt().paint_count());
    let mut patched = Vec::new();

    app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.055);
    let at1 = start + Duration::from_millis(16);
    super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at1, &mut patched)
        .expect("no-op due timer must stay on loop_step");
    assert!(!patched.is_empty(), "continuous cycle slot must be patched");
    assert_eq!(c.polls.get(), 2, "due timer polls exactly once");
    assert_eq!((c.views.get(), app.rt().stats.commits, app.rt().paint_count()), before);
    let next_due = app.rt().poll_wake_deadline().expect("repeating timer re-armed");
    assert!((next_due - 0.105).abs() < 1e-9, "unexpected next_due={next_due}");

    // Frame before the next deadline does not re-poll.
    app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.070);
    let at2 = at1 + Duration::from_millis(16);
    super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at2, &mut patched)
        .expect("frame before next timer stays on loop_step");
    assert_eq!(c.polls.get(), 2, "must not re-poll before next deadline");

    // One-shot no-op timer drains its deadline and cannot busy-loop.
    c.mode.set(4);
    app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.110);
    let at3 = at2 + Duration::from_millis(16);
    super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at3, &mut patched)
        .expect("one-shot no-op timer stays on loop_step");
    assert_eq!(c.polls.get(), 3);
    assert_eq!(app.rt().poll_wake_deadline(), None, "consumed one-shot timer must clear deadline");
    assert_eq!((c.views.get(), app.rt().stats.commits, app.rt().paint_count()), before);

    // (b) Mutating, input-queuing, immediate-wake, and visual-flag polls fall back without double-polling.
    for mode in [1u8, 2, 3, 6] {
        let (start, mut clock, mut app, c) = make(Cycle::DISPLAY_RATE, 0);
        c.mode.set(mode);
        let before = (c.views.get(), app.rt().stats.commits, app.rt().paint_count());
        let mut patched = Vec::new();
        app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.055);
        let at1 = start + Duration::from_millis(16);
        assert_eq!(
            super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at1, &mut patched),
            Err("timer due"),
            "mode {mode} must fall back to an ordinary frame"
        );
        assert_eq!(clock.last(), start, "mode {mode} must not advance FrameClock on fallback");
        assert_eq!(c.polls.get(), 2, "mode {mode} polls once during refusal");
        assert_eq!(app.rt().paint_count(), before.2);

        let _ = app.clock_advance(&mut clock, at1, false);
        assert_eq!(c.polls.get(), 2, "mode {mode} fallback frame must not double-poll");
        if mode == 1 {
            assert_eq!(c.value.get(), 1);
            assert_eq!(app.rt().stats.commits, before.1 + 1);
            assert_eq!(c.views.get(), before.0 + 1);
            assert_eq!(app.rt().paint_count(), before.2 + 1);
        } else if mode == 2 {
            assert!(!app.rt().has_pending_input(), "queued key must be drained by fallback frame");
        } else if mode == 3 {
            // Subsequent frame while `wake_after(ZERO)` (`steps_frames`) is armed must not pre-poll.
            app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.071);
            let at2 = at1 + Duration::from_millis(16);
            assert_eq!(
                super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at2, &mut patched),
                Err("timer due"),
            );
            assert_eq!(c.polls.get(), 2, "steps_frames poll must run in frame_step, not pre-poll");
            let _ = app.clock_advance(&mut clock, at2, false);
            assert_eq!(c.polls.get(), 3);
        } else if mode == 6 {
            assert!(app.rt().images.animated_images_paused());
        }
    }

    // (c) Stepped cycle: no-op timer before `loop_wake` returns `"no loop due"` without double-poll,
    // and once both are due takes `loop_step` in place.
    let (start, mut clock, mut app, c) = make(15.0, 5);
    let mut patched = Vec::new();
    app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.025);
    let at1 = start + Duration::from_millis(25);
    assert_eq!(
        super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at1, &mut patched),
        Err("no loop due"),
    );
    assert_eq!(c.polls.get(), 2);
    let _ = app.clock_advance(&mut clock, at1, false);
    assert_eq!(c.polls.get(), 2, "stepped-cycle fallback must not double-poll");

    let paints1 = app.rt().paint_count();
    let loop_due = app.rt().motion_wake_deadline().expect("stepped cycle wake armed");
    let target = loop_due + 0.005;
    app.rt_mut().frame.test_clock_mut().expect("test clock").seek(target);
    let at2 = at1 + Duration::from_secs_f64((target - 0.025).max(0.001));
    super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at2, &mut patched)
        .expect("due stepped cycle with due no-op timer must take loop_step");
    assert_eq!(c.polls.get(), 3);
    assert_eq!(app.rt().paint_count(), paints1, "stepped cycle + no-op timer skips full paint");
    // (d) `Tx::request_poll()` stays un-converted so the fallback `frame_step` runs the same-frame
    // follow-up poll (`drain.rs`) rather than deferring it as `wake_after(ZERO)`.
    let (start, mut clock, mut app, c) = make(Cycle::DISPLAY_RATE, 0);
    c.mode.set(7);
    let mut patched = Vec::new();
    app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.055);
    let at1 = start + Duration::from_millis(16);
    assert_eq!(
        super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at1, &mut patched),
        Err("timer due"),
    );
    assert_eq!(c.polls.get(), 2, "initial due poll ran once");
    assert!(app.rt().frame.pending.request_poll, "request_poll must stay raw in frame.pending");
    assert!(app.rt().frame.pending.wakes.is_empty(), "request_poll must not turn into wake_after(ZERO)");
    let _ = app.clock_advance(&mut clock, at1, false);
    assert_eq!(c.polls.get(), 3, "same-frame follow-up poll must execute inside fallback frame_step");
    assert!(!app.rt().frame.pending.request_poll);
    let next_due = app.rt().poll_wake_deadline().expect("follow-up poll re-armed 50 ms");
    assert!((next_due - 0.105).abs() < 1e-9, "unexpected next_due={next_due}");

    // (e) `EndOfFrameRequests` (such as `Tx::open_url_then`) are NOT latched during the pre-poll;
    // they stay staged in `frame.pending` until ordinary `frame_step` end-of-frame delivery.
    let (start, mut clock, mut app, c) = make(Cycle::DISPLAY_RATE, 0);
    c.mode.set(10);
    let mut patched = Vec::new();
    app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.055);
    let at1 = start + Duration::from_millis(16);
    assert_eq!(
        super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at1, &mut patched),
        Err("timer due"),
    );
    assert_eq!(c.polls.get(), 2);
    assert_eq!(app.rt().frame.pending.cold().map_or(0, |cold| cold.open_urls.len()), 1);
    assert!(app.rt_mut().host.take_url_requests().is_empty(), "open_url_then must not fire during pre-poll");
    assert!(app.rt().frame.queue.is_empty(), "url_opened callback must not queue before frame_step");
    let _ = app.clock_advance(&mut clock, at1, false);
    assert_eq!(c.polls.get(), 2, "fallback frame_step must not double-poll");
    assert_eq!(app.rt().frame.pending.cold().map_or(0, |cold| cold.open_urls.len()), 0);
    assert_eq!(app.rt_mut().host.take_url_requests(), vec!["https://example.com/docs".to_string()]);

    // (f) `Tx::instant()` and `Tx::settle()` on a `false`-returning poll fail closed to fallback
    // and never leak into an unrelated subsequent frame's commit mode.
    let animate = Tx::default().commit;
    let instant = { let mut t = Tx::default(); t.instant(); t.commit };
    let settle = { let mut t = Tx::default(); t.settle(); t.commit };
    for (mode, expected) in [(8u8, instant), (9u8, settle)] {
        let (start, mut clock, mut app, c) = make(Cycle::DISPLAY_RATE, 0);
        c.mode.set(mode);
        let mut patched = Vec::new();
        app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.055);
        let at1 = start + Duration::from_millis(16);
        assert_eq!(
            super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at1, &mut patched),
            Err("timer due"),
        );
        assert_eq!(c.polls.get(), 2);
        assert_eq!(app.rt().frame.pending.commit, expected);
        let _ = app.clock_advance(&mut clock, at1, false);
        assert_eq!(c.polls.get(), 2, "mode {mode} must not double-poll");
        assert_eq!(app.rt().frame.pending.commit, animate, "mode {mode} must not leak past fallback frame");

        // Subsequent unrelated no-op timer stays on `loop_step` with default commit mode.
        c.mode.set(0);
        app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.110);
        let at2 = at1 + Duration::from_millis(16);
        super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at2, &mut patched)
            .expect("subsequent unrelated no-op timer stays on loop_step");
        assert_eq!(app.rt().frame.pending.commit, animate);
    }

    // Pre-existing non-default commit mode on `frame.pending` also refuses pre-polling without calling `poll`.
    let (start, mut clock, mut app, c) = make(Cycle::DISPLAY_RATE, 0);
    app.rt_mut().frame.pending.instant();
    let mut patched = Vec::new();
    app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.055);
    let at1 = start + Duration::from_millis(16);
    assert_eq!(
        super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at1, &mut patched),
        Err("timer due"),
    );
    assert_eq!(c.polls.get(), 1, "dirty frame.pending commit mode must skip pre-poll");
    let _ = app.clock_advance(&mut clock, at1, false);
    assert_eq!(c.polls.get(), 2);
    assert_eq!(app.rt().frame.pending.commit, animate);

    // (g) Positive relative wake delays that expired during polling count as due (`has_due_wake_at`).
    const K: WakeKey = WakeKey::new(7);
    let mut tx = Tx::default();
    tx.wake_after(Duration::from_millis(5));
    assert!(tx.has_due_wake_at(1.0, 1.010, 0), "expired positive relative wake must be due");
    assert!(!tx.has_due_wake_at(1.0, 1.002, 0), "future positive relative wake is not due");
    let mut ktx = Tx::default();
    ktx.wake_after_key(K, Duration::from_millis(5));
    assert!(ktx.has_due_wake_at(1.0, 1.005, 0), "keyed positive relative wake at boundary is due");
    ktx.cancel_wake(K);
    assert!(!ktx.has_due_wake_at(1.0, 1.005, 0), "cancelled keyed wake is not due");
    assert!(ktx.is_timer_only(), "cancelled keyed wake alone remains timer-only");

    // (h) `hover_dirty` with an active pointer still fails closed so `frame_step` runs
    // `update_interaction`, after which subsequent due no-op timers stay on `loop_step`.
    let (start, mut clock, mut app, c) = make(Cycle::DISPLAY_RATE, 0);
    app.rt_mut().pointer.pos = Some((4.0, 4.0));
    let mut patched = Vec::new();
    app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.055);
    let at1 = start + Duration::from_millis(16);
    assert_eq!(
        super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at1, &mut patched),
        Err("timer due"),
    );
    assert_eq!(c.polls.get(), 1, "active hover_dirty must skip pre-poll");
    let (animating, _) = app.clock_advance(&mut clock, at1, false);
    assert!(animating);
    assert_eq!(c.polls.get(), 2);
    assert!(!app.rt().pointer.hover_dirty);
    app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.110);
    let at2 = at1 + Duration::from_millis(16);
    super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at2, &mut patched)
        .expect("clean active pointer resumes loop_step on next due no-op timer");
    assert_eq!(c.polls.get(), 3);

    // (i) `hover_dirty` on a tree with hover/press visuals fails closed even with no active
    // pointer or keyboard interaction so `frame_step` runs `update_interaction` and delivers
    // unchanged-target `hover_motion` completion tokens (as well as velocity/decay impulses).
    {
        use crate::{Anim, AnimExt, MotionEvent};

        fn hover_motion_view(_: &Counters, _: &mut Cx<Counters>) -> El {
            col()
                .size(200.0, 80.0)
                .child(
                    el().size(16.0, 16.0)
                        .fill(Color::WHITE)
                        .a11y_hidden()
                        .cycle(Cycle {
                            period: 1.0,
                            phase: 0.0,
                            stops: STOPS,
                            still: 0.5,
                            fps: Cycle::DISPLAY_RATE,
                        }),
                )
                .child(
                    el().key("tok")
                        .size(16.0, 16.0)
                        .fill(Color::BLACK)
                        .hover(Color::WHITE)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT.completion(77)),
                )
        }

        let start = crate::time::now();
        let mut clock = FrameClock::new(start);
        let c = Counters {
            polls: Rc::new(Cell::new(0)),
            views: Rc::new(Cell::new(0)),
            value: Rc::new(Cell::new(0)),
            mode: Rc::new(Cell::new(0)),
            fps: Cycle::DISPLAY_RATE,
        };
        let mut rt = Runtime::new(c.clone(), hover_motion_view, (200.0, 80.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_live_visible(true);
        rt.wall_start = Some(start);
        rt.frame.set_test_clock(ManualClock::new(60.0));
        rt.poll = Some(poll);
        assert!(rt.frame(0.0));
        let mut app = test_app(rt, None, None);
        assert!(
            app.rt().pointer.hover_dirty && app.rt().pointer.pos.is_none(),
            "frame 0 without pointer leaves initial hover_dirty set",
        );
        assert!(app.rt().motion_events().is_empty());

        let mut patched = Vec::new();
        app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.055);
        let at1 = start + Duration::from_millis(16);
        assert_eq!(
            super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at1, &mut patched),
            Err("timer due"),
            "unhovered hover_motion element with hover_dirty must fall back to frame_step",
        );
        assert_eq!(c.polls.get(), 1, "hover_motion hover_dirty must skip pre-poll");

        let (animating, _) = app.clock_advance(&mut clock, at1, false);
        assert!(animating);
        assert_eq!(c.polls.get(), 2);
        assert!(!app.rt().pointer.hover_dirty);
        assert!(
            app.rt().motion_events().iter().any(|e| matches!(
                e,
                MotionEvent::Completed { token: 77, finished: true, .. }
            )),
            "fallback frame_step must deliver completion token 77, got {:?}",
            app.rt().motion_events(),
        );

        app.rt_mut().frame.test_clock_mut().expect("test clock").seek(0.110);
        let at2 = at1 + Duration::from_millis(16);
        super::loop_step_with_timer_poll_into(&mut clock, &mut *app, at2, &mut patched)
            .expect("clean unhovered hover_motion resumes loop_step on next due no-op timer");
        assert_eq!(c.polls.get(), 3);
    }
}
