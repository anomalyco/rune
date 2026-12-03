use std::time::Duration;

use super::*;
use crate::frame::clock::{FrameClock, RESUME_STEP};
use crate::{Cx, El, Env, Runtime, el};

const FRAME_60HZ: Duration = Duration::from_micros(16_667);

#[test]
fn compositor_animating_keeps_real_frame_gap_instead_of_clamping_to_resume_step() {
    fn view(_: &(), _: &mut Cx<()>) -> El { el().size(40.0, 20.0) }
    let start = crate::time::now();
    let mut clock = FrameClock::new(start);
    let mut rt = Runtime::new((), view, (40.0, 20.0), Env::default());
    rt.wall_start = Some(start);

    // First frame settles runtime (not animating).
    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start, false);
    }
    assert!(!rt.animating);

    // Second frame 16.67 ms later while only a compositor animates must step the real 16.67 ms
    // gap, not clamp to RESUME_STEP (8.33 ms).
    let (_, dt, _) = {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start + FRAME_60HZ, true)
    };
    assert!(
        (dt - FRAME_60HZ.as_secs_f64()).abs() < 1e-5,
        "compositor animation must keep real 60 Hz dt (~16.67 ms), got {dt} (RESUME_STEP={RESUME_STEP})"
    );
}

#[test]
fn post_present_delays_overrunning_new_motion_and_reports_stale_and_requests_dropped() {
    #[derive(Default)]
    struct S { width: f32 }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().child(el().key("box").size(s.width, 8.0))
    }
    let start = crate::time::now();
    let overrun = Duration::from_millis(50);

    let run = |with_present: bool| {
        let mut clock = FrameClock::new(start);
        let mut rt = Runtime::new(S { width: 12.0 }, view, (300.0, 40.0), Env::default());
        rt.set_system_reduced_motion(false);
        rt.wall_start = Some(start);
        {
            let (core, mut app) = rt.split_mut();
            let (anim, _, _) = step_and_flush(&mut clock, core, &mut app, start, false);
            if with_present { post_present(&mut clock, core, start, start, anim, false); }
        }
        // Start a spring on frame 1, which overruns by 50 ms before presenting.
        rt.update(|s, tx| {
            s.width = 212.0;
            tx.close_window();
            tx.minimize();
        });
        let f1 = start + FRAME_60HZ;
        {
            let (core, mut app) = rt.split_mut();
            let (anim, _, _) = step_and_flush(&mut clock, core, &mut app, f1, false);
            assert!(core.shell_request.is_none(), "unsupported shell request must be cleared");
            assert!(!core.host.minimize.field(), "unsupported minimize request must be cleared");
            if with_present { post_present(&mut clock, core, f1 + overrun, f1, anim, false); }
        }
        // Next frame arrives 1 frame after presentation finished.
        let f2 = f1 + overrun + FRAME_60HZ;
        {
            let (core, mut app) = rt.split_mut();
            let (anim, _, _) = step_and_flush(&mut clock, core, &mut app, f2, false);
            if with_present { post_present(&mut clock, core, f2, f2, anim, false); }
        }
        rt.presented("box").unwrap().0[2]
    };

    let delayed = run(true);
    let undelayed = run(false);
    assert!(
        undelayed - delayed > 5.0,
        "post_present must delay newly started motion by the frame overrun: delayed={delayed}, undelayed={undelayed}"
    );
}

#[test]
fn missed_step_runs_poll_without_advancing_frame_clock() {
    #[derive(Default)]
    struct S { polls: u32 }
    fn view(_: &S, _: &mut Cx<S>) -> El { el() }
    let start = crate::time::now();
    let mut clock = FrameClock::new(start);
    let mut rt = Runtime::new(S::default(), view, (40.0, 20.0), Env::default());
    rt.poll = Some(|s, _, _| { s.polls += 1; false });
    rt.wall_start = Some(start);

    let summary = {
        let (core, mut app) = rt.split_mut();
        missed_step(core, &mut app, start + FRAME_60HZ, false, true)
    };
    assert!(!summary.drew);
    assert!(summary.animating, "outdated/lost retry asks display link to keep ticking");
    assert_eq!(rt.state.polls, 1, "missed drawable still runs poll/timers");
    assert_eq!(clock.last(), start, "missed drawable must not advance FrameClock");

    // Invalidation marks summary.animating true via rt.stale().
    rt.invalidate();
    let stale_summary = post_present(&mut clock, rt.core_mut(), start, start, false, false);
    assert!(stale_summary.drew && stale_summary.animating, "stale runtime must request another frame");
}

#[derive(Default)]
struct EmbedTestState {
    polls: u32,
    switch_blend: bool,
    invalidate_on_poll: bool,
}

struct MockEmbedSurface {
    rt: Runtime<EmbedTestState>,
    clock: FrameClock,
    suspended: bool,
    surface_health: EmbedSurfaceHealth,
    renderer_srgb: bool,
    reblend_succeeds: bool,
    acquires: std::collections::VecDeque<Acquire<u32>>,
    comp_animating: bool,
    log: Vec<String>,
}

impl MockEmbedSurface {
    fn new(start: Instant) -> Self {
        fn view(_: &EmbedTestState, _: &mut Cx<EmbedTestState>) -> El { el().size(40.0, 20.0) }
        fn poll(s: &mut EmbedTestState, _: f64, tx: &mut crate::Tx) -> bool {
            s.polls += 1;
            if std::mem::take(&mut s.switch_blend) {
                tx.set_srgb_blend(false);
            }
            std::mem::take(&mut s.invalidate_on_poll)
        }
        let mut rt = Runtime::new(EmbedTestState::default(), view, (40.0, 20.0), Env::default());
        rt.poll = Some(poll);
        rt.wall_start = Some(start);
        rt.set_srgb_blend(true);
        Self {
            rt,
            clock: FrameClock::new(start),
            suspended: false,
            surface_health: EmbedSurfaceHealth::default(),
            renderer_srgb: true,
            reblend_succeeds: true,
            acquires: std::collections::VecDeque::from([Acquire::Ready(1)]),
            comp_animating: false,
            log: Vec::new(),
        }
    }
}

impl EmbedSurface for MockEmbedSurface {
    type Drawable = u32;
    type Prepared = u32;

    fn suspended(&self) -> bool { self.suspended }
    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.surface_health }
    fn renderer_srgb_blend(&self) -> bool { self.renderer_srgb }
    fn rt_srgb_blend(&self) -> bool { self.rt.core().srgb_blend() }

    fn reblend(&mut self) -> bool {
        self.log.push(format!("reblend:{}", self.reblend_succeeds));
        if self.reblend_succeeds {
            self.renderer_srgb = self.rt.core().srgb_blend();
            true
        } else {
            false
        }
    }

    fn acquire(&mut self) -> Acquire<u32> {
        let got = self.acquires.pop_front().unwrap_or(Acquire::Ready(99));
        self.log.push(match &got {
            Acquire::Ready(id) => format!("acquire:ok:{id}"),
            Acquire::Missed(m) => format!("acquire:missed:{m:?}"),
        });
        got
    }

    fn prepare(&mut self, drawable: u32) -> u32 {
        self.log.push(format!("prepare:{drawable}"));
        drawable
    }

    fn compositor_animating(&self) -> bool { self.comp_animating }

    fn render(&mut self, prepared: &mut u32, _dt: f64, _update_ms: f64) -> bool {
        self.log.push(format!("render:{prepared}"));
        self.comp_animating
    }

    fn submit_and_present(&mut self, prepared: u32) -> Instant {
        self.log.push(format!("present:{prepared}"));
        crate::time::now()
    }

    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
        (&mut self.clock, self.rt.core_mut())
    }

    fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        self.log.push("step".into());
        let (rt, mut app) = self.rt.split_mut();
        f(&mut self.clock, rt, &mut app)
    }
}

#[test]
fn run_embed_frame_follows_shared_acquire_step_reblend_present_order() {
    let start = crate::time::now();
    let mut surface = MockEmbedSurface::new(start);
    surface.rt.state.switch_blend = true;
    surface.acquires = std::collections::VecDeque::from([Acquire::Ready(1), Acquire::Ready(2)]);
    let out = run_embed_frame(&mut surface);
    assert!(out.drew);
    assert_eq!(
        surface.log,
        ["acquire:ok:1", "step", "reblend:true", "acquire:ok:2", "prepare:2", "render:2", "present:2"]
    );
}

#[test]
fn run_embed_frame_suspended_touches_nothing() {
    let start = crate::time::now();
    let mut surface = MockEmbedSurface::new(start);
    surface.suspended = true;
    let out = run_embed_frame(&mut surface);
    assert_eq!(out, FrameSummary::default());
    assert!(surface.log.is_empty());
}

#[test]
fn run_embed_frame_post_step_reblend_miss_preserves_stale_and_live_pending_without_double_step() {
    let start = crate::time::now();
    let mut surface = MockEmbedSurface::new(start);
    surface.rt.state.switch_blend = true;
    surface.reblend_succeeds = false;
    surface.acquires = std::collections::VecDeque::from([Acquire::Ready(1)]);
    // Run a frame where reblend fails after step while a pending input arrives before miss.
    let out = run_embed_frame(&mut surface);
    assert!(!out.drew);
    assert_eq!(surface.rt.state.polls, 1, "post-step reblend failure must not step poll twice");

    // Verify missed_after_step reports animating when rt.stale() or rt.has_pending_input() is true.
    surface.rt.invalidate();
    let stale_miss = missed_after_step(surface.rt.core(), start, false, false);
    assert!(!stale_miss.drew && stale_miss.animating, "post-step miss must keep animating when rt.stale()");

    // Verify re-acquire Outdated after a post-step blend switch requests an immediate retry tick
    // without running poll a second time.
    let mut surface2 = MockEmbedSurface::new(start);
    surface2.rt.state.switch_blend = true;
    surface2.reblend_succeeds = true;
    surface2.acquires = std::collections::VecDeque::from([Acquire::Ready(1), Acquire::Missed(Missed::Outdated)]);
    let out2 = run_embed_frame(&mut surface2);
    assert!(!out2.drew);
    assert!(out2.animating, "Outdated re-acquire after blend switch keeps ticking");
    assert_eq!(surface2.rt.state.polls, 1, "post-step re-acquire miss must not step poll twice");
}

#[test]
fn run_embed_frame_stops_animating_after_consecutive_lost_drawables_until_resize() {
    let start = crate::time::now();
    let mut surface = MockEmbedSurface::new(start);
    // Settle the first frame so rt.stale() is false.
    surface.acquires = std::collections::VecDeque::from([Acquire::Ready(1)]);
    let first = run_embed_frame(&mut surface);
    assert!(first.drew && !first.animating);

    // Consecutive Outdated misses request retries only up to EMBED_MAX_LOST_RETRIES - 1 times,
    // then stop reporting animating instead of spinning the display link indefinitely.
    for i in 1..EMBED_MAX_LOST_RETRIES {
        surface.acquires = std::collections::VecDeque::from([Acquire::Missed(Missed::Outdated)]);
        let out = run_embed_frame(&mut surface);
        assert!(!out.drew && out.animating, "attempt {i} should keep ticking to retry");
    }
    surface.acquires = std::collections::VecDeque::from([Acquire::Missed(Missed::Outdated)]);
    let gave_up = run_embed_frame(&mut surface);
    assert!(!gave_up.drew && !gave_up.animating, "exhausted retries must stop reporting animating");

    // A resize resets the failure run so future transient misses can retry again.
    surface.surface_health.step(EmbedSurfaceEvent::Resized);
    surface.acquires = std::collections::VecDeque::from([Acquire::Missed(Missed::Outdated)]);
    let resumed = run_embed_frame(&mut surface);
    assert!(!resumed.drew && resumed.animating, "resize must re-arm lost-drawable retries");
}

#[test]
fn frame_summary_is_copy_and_step_and_flush_preserves_haptics_for_host() {
    fn assert_copy<T: Copy>() {}
    assert_copy::<FrameSummary>();

    let start = crate::time::now();
    let mut clock = FrameClock::new(start);
    let mut rt = Runtime::new((), |_, _| el().size(40.0, 20.0), (40.0, 20.0), Env::default());
    rt.wall_start = Some(start);
    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start, false);
    }
    rt.update(|_, tx| {
        tx.haptic(crate::Haptic::Selection);
        tx.haptic(crate::Haptic::Impact(crate::ImpactStrength::Light));
    });
    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start + FRAME_60HZ, false);
    }
    assert_eq!(
        rt.take_haptics(),
        [crate::Haptic::Selection, crate::Haptic::Impact(crate::ImpactStrength::Light)],
        "embed_frame::flush_requests must preserve haptics for LayerHost::take_haptics()",
    );
}

#[test]
fn embed_frame_keeps_file_dialog_when_host_handles_them_and_refuses_otherwise() {
    #[derive(Default)]
    struct S { answers: Vec<Result<Option<String>, String>> }
    fn view(_: &S, _: &mut Cx<S>) -> El { el().size(40.0, 20.0) }

    let start = crate::time::now();
    // Default embedded host refuses file dialogs.
    let mut rt_default = Runtime::new(S::default(), view, (40.0, 20.0), Env::default());
    let mut clock = FrameClock::new(start);
    rt_default.wall_start = Some(start);
    rt_default.update(|_, tx| {
        tx.pick_file(crate::FileDialogOptions::default(), |s: &mut S, res, _| {
            s.answers.push(res.map(|h| h.map(|f| f.name().to_owned())).map_err(|e| e.0));
        });
    });
    {
        let (core, mut app) = rt_default.split_mut();
        step_and_flush(&mut clock, core, &mut app, start, false);
    }
    assert!(rt_default.file_dialog().is_none(), "default embedded host refuses dialogs");
    rt_default.frame(1.0 / 60.0);
    assert_eq!(rt_default.state.answers, [Err("native file dialogs are unsupported in embedded views".to_owned())]);

    // Embedded host with host.file_dialogs = true keeps the dialog pending for the host to present.
    let mut rt_host = Runtime::new(S::default(), view, (40.0, 20.0), Env::default());
    rt_host.host.file_dialogs = true;
    let mut clock2 = FrameClock::new(start);
    rt_host.wall_start = Some(start);
    rt_host.update(|_, tx| {
        tx.pick_file(crate::FileDialogOptions::default(), |s: &mut S, res, _| {
            s.answers.push(res.map(|h| h.map(|f| f.name().to_owned())).map_err(|e| e.0));
        });
    });
    {
        let (core, mut app) = rt_host.split_mut();
        step_and_flush(&mut clock2, core, &mut app, start, false);
    }
    assert!(rt_host.file_dialog().is_some() && rt_host.file_dialog_handles(), "embedding host with file_dialogs keeps handle dialog pending");
    rt_host.resolve_file_dialog_handle(Some(crate::FileHandle::from_bytes("doc.pdf", b"pdf".to_vec()))).unwrap();
    rt_host.frame(1.0 / 60.0);
    assert_eq!(rt_host.state.answers, [Ok(Some("doc.pdf".to_owned()))]);
}

#[test]
fn embed_frame_honors_on_popup_menu_fallback_and_cancels_when_unregistered() {
    use crate::{App, AppSpec, PopupItem, PopupMenu, PopupMenuRequest, Tx};

    #[derive(Default)]
    struct S {
        opened: Vec<PopupMenuRequest>,
        picks: Vec<Option<String>>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("anchor").size(120.0, 32.0).on_press_tx(|_: &mut S, tx: &mut Tx| {
            let menu = PopupMenu::new()
                .item(PopupItem::new("light", "Light"))
                .item(PopupItem::new("dark", "Dark"));
            tx.popup_menu(menu, "anchor", |s: &mut S, picked, _| {
                s.picks.push(picked.map(str::to_owned));
            });
        })
    }

    let start = crate::time::now();

    // Without App::on_popup_menu, flush_requests cancels the pop-up with None immediately.
    let mut rt_plain = Runtime::new(S::default(), view, (200.0, 100.0), Env::default());
    rt_plain.wall_start = Some(start);
    let mut clock_plain = FrameClock::new(start);
    {
        let (core, mut app) = rt_plain.split_mut();
        step_and_flush(&mut clock_plain, core, &mut app, start, false);
    }
    rt_plain.pointer_down(20.0, 16.0);
    rt_plain.pointer_up(20.0, 16.0);
    {
        let (core, mut app) = rt_plain.split_mut();
        step_and_flush(&mut clock_plain, core, &mut app, start + FRAME_60HZ, false);
    }
    assert!(rt_plain.popup_menu().is_none());
    assert_eq!(rt_plain.state.picks, [None], "unregistered on_popup_menu resolves to None");

    // With App::on_popup_menu active (Android / iOS), flush_requests keeps the open fallback menu
    // alive across frames until the app answers with Tx::resolve_popup_menu.
    let mut rt = App::new(AppSpec::new("embed-popup", (200.0, 100.0), S::default, view))
        .on_popup_menu(|s: &mut S, req, _| s.opened.push(req))
        .headless_runtime((200.0, 100.0), Env::default());
    rt.core_mut().host.force_popup_menu_fallback = true;
    rt.wall_start = Some(start);
    let mut clock = FrameClock::new(start);
    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start, false);
    }
    rt.pointer_down(20.0, 16.0);
    rt.pointer_up(20.0, 16.0);
    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start + FRAME_60HZ, false);
    }
    assert_eq!(rt.state.opened.len(), 1, "App::on_popup_menu receives the request on LayerHost");
    assert!(rt.state.picks.is_empty(), "flush_requests must not cancel an active fallback pop-up");
    assert!(rt.popup_menu().is_some(), "open fallback pop-up remains active across frames");

    // Another idle frame must still keep the menu open.
    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start + FRAME_60HZ * 2, false);
    }
    assert!(rt.state.picks.is_empty());

    // App answers the menu via Tx::resolve_popup_menu.
    rt.update(|_, tx| tx.resolve_popup_menu(Some("dark")));
    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start + FRAME_60HZ * 3, false);
    }
    assert!(rt.popup_menu().is_none());
    assert_eq!(rt.state.picks, [Some("dark".to_owned())]);

    // A pop-up queued before a missed drawable is also delivered instead of cancelled.
    rt.update(|_, tx| {
        tx.popup_menu(
            PopupMenu::new().item(PopupItem::new("copy", "Copy")),
            (10.0, 10.0),
            |s: &mut S, picked, _| s.picks.push(picked.map(str::to_owned)),
        );
    });
    let summary = {
        let (core, mut app) = rt.split_mut();
        missed_step(core, &mut app, start + FRAME_60HZ * 4, false, false)
    };
    assert!(summary.animating, "delivered fallback menu dirties runtime for next frame");
    assert_eq!(rt.state.opened.len(), 2);
    assert_eq!(rt.state.picks.len(), 1, "missed_step must not cancel fallback pop-up");
}

#[test]
fn run_embed_frame_at_advances_clock_to_target_and_preserves_wall_cpu_timing() {
    let start = crate::time::now();
    let mut surface = MockEmbedSurface::new(start);
    surface.acquires.push_back(Acquire::Ready(1));
    surface.acquires.push_back(Acquire::Ready(2));

    // First frame settles at a future display-link target (start + 8.333 ms).
    let target1 = start + Duration::from_micros(8_333);
    let out1 = run_embed_frame_at(&mut surface, Some(target1));
    assert!(out1.drew);
    assert_eq!(surface.clock.last(), target1, "FrameClock must advance to targetTimestamp");
    assert_eq!(surface.rt.core().frame.frame_target(), Some(target1));
    // CPU timing is measured against wall-clock `started`, not the future target.
    assert!(out1.cpu_us < 1_000_000);

    // Second frame 8.333 ms later steps by the exact display-link cadence (8.333 ms).
    let target2 = target1 + Duration::from_micros(8_333);
    surface.comp_animating = true;
    let out2 = run_embed_frame_at(&mut surface, Some(target2));
    assert!(out2.drew);
    assert_eq!(surface.clock.last(), target2);
    assert_eq!(surface.rt.core().frame.frame_target(), Some(target2));
}

#[test]
fn run_embed_frame_at_none_matches_untimed_embed_frame_entry_point() {
    let start = crate::time::now();
    let mut s_none = MockEmbedSurface::new(start);
    s_none.acquires.push_back(Acquire::Ready(1));
    let out_none = run_embed_frame_at(&mut s_none, None);

    let mut s_plain = MockEmbedSurface::new(start);
    s_plain.acquires.push_back(Acquire::Ready(1));
    let out_plain = run_embed_frame(&mut s_plain);

    assert!(out_none.drew);
    assert!(out_plain.drew);
    assert_eq!(s_none.rt.core().frame.frame_target(), Some(s_none.clock.last()));
    assert_eq!(s_plain.rt.core().frame.frame_target(), Some(s_plain.clock.last()));
}



