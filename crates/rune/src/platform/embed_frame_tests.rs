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
        el().key("anchor").size(120.0, 32.0).on_press(|_: &mut S, tx: &mut Tx| {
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

// Partial-redraw tests skip adapters where `Gpu::forces_whole_frames()` is true (DX12 WARP and
// legacy Intel DX12), matching `EmbedDamage::prepare` clearing `in_place` on those adapters.
#[cfg(not(target_arch = "wasm32"))]
mod damage_tests {
    use super::*;
    use crate::Color;
    use crate::render::{Gpu, KeptDraw, OFFSCREEN_FORMAT, Renderer};

    #[derive(Clone, Copy)]
    struct CaretScene {
        caret_on: bool,
        blur: bool,
        overlap_blur: bool,
    }

    fn caret_view(s: &CaretScene, _: &mut Cx<CaretScene>) -> El {
        let bg = Color { r: 0.08, g: 0.08, b: 0.1, a: 1.0 };
        let (cx, cy) = if s.overlap_blur { (20.0, 20.0) } else { (200.0, 200.0) };
        let caret = el()
            .absolute(cx, cy)
            .size(2.0, 20.0)
            .fill(if s.caret_on { Color::WHITE } else { bg });
        let root = el().w_full().h_full().fill(bg).child(caret);
        if s.blur {
            root.child(
                el().absolute(10.0, 10.0)
                    .size(60.0, 30.0)
                    .backdrop_blur(4.0)
                    .fill(Color { r: 0.2, g: 0.2, b: 0.25, a: 0.4 }),
            )
        } else {
            root
        }
    }

    fn halo_caret_view(caret_on: &bool, _: &mut Cx<bool>) -> El {
        let bg = Color { r: 0.06, g: 0.07, b: 0.1, a: 1.0 };
        el().w_full().h_full().fill(bg)
            .child(el().absolute(24.0, 0.0).size(36.0, 140.0).fill(Color { r: 0.9, g: 0.25, b: 0.2, a: 1.0 }))
            .child(el().absolute(78.0, 0.0).size(36.0, 140.0).fill(Color { r: 0.2, g: 0.65, b: 0.95, a: 1.0 }))
            .child(el().absolute(16.0, 12.0).size(160.0, 36.0).radius(12.0).backdrop_blur(10.0).fill(Color { r: 0.14, g: 0.15, b: 0.19, a: 0.42 }))
            // Strictly after toolbar blur, inside +3σ (32 px) reach (y=58 < 80), outside blur.rect+1 (49).
            .child(el().absolute(44.0, 58.0).size(2.0, 18.0).fill(if *caret_on { Color::WHITE } else { bg }))
    }

    struct PreparedHeadless {
        encoder: rune_gpu::CommandEncoder,
        size: (u32, u32),
    }

    struct HeadlessEmbedSurface {
        gpu: Gpu,
        renderer: Renderer,
        damage: EmbedDamage,
        health: EmbedSurfaceHealth,
        clock: FrameClock,
        rt: Runtime<CaretScene>,
        _texture: rune_gpu::Texture,
        view: rune_gpu::TextureView,
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        usage: rune_gpu::TextureUsages,
        swap: u64,
        has_compositor: bool,
        has_alpha: bool,
        last_was_armed: bool,
        step_now: Instant,
    }

    impl HeadlessEmbedSurface {
        fn new(
            gpu: Gpu,
            size: (u32, u32),
            format: rune_gpu::TextureFormat,
            usage: rune_gpu::TextureUsages,
            srgb_blend: bool,
            initial: CaretScene,
        ) -> Self {
            let mut renderer = Renderer::new(&gpu.device, format);
            renderer.attach_gpu(&gpu);
            renderer.set_retained_damage_policy(rune_render_core::damaged::RetainedDamagePolicy::Standard);
            renderer.set_srgb_blend(srgb_blend);
            let texture = Self::make_texture(&gpu.device, size, format, usage);
            let view = texture.create_view(&Default::default());
            let start = crate::time::now();
            let mut rt = Runtime::new(
                initial,
                caret_view,
                (size.0 as f32, size.1 as f32),
                Env::new(true, 1.0),
            );
            rt.core_mut().set_srgb_blend(srgb_blend);
            rt.wall_start = Some(start);
            Self {
                gpu,
                renderer,
                damage: EmbedDamage::default(),
                health: EmbedSurfaceHealth::default(),
                clock: FrameClock::new(start),
                rt,
                _texture: texture,
                view,
                size,
                format,
                usage,
                swap: 1,
                has_compositor: false,
                has_alpha: false,
                last_was_armed: false,
                step_now: start,
            }
        }

        fn make_texture(
            device: &rune_gpu::Device,
            size: (u32, u32),
            format: rune_gpu::TextureFormat,
            usage: rune_gpu::TextureUsages,
        ) -> rune_gpu::Texture {
            device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some("embed damage test target"),
                size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        }

        fn resize(&mut self, size: (u32, u32)) {
            self.size = size;
            self.swap += 1;
            self._texture = Self::make_texture(&self.gpu.device, size, self.format, self.usage);
            self.view = self._texture.create_view(&Default::default());
            self.rt.core_mut().set_viewport((size.0 as f32, size.1 as f32), 1.0);
        }

        fn tick(&mut self) -> Result<KeptDraw, &'static str> {
            self.step_now += FRAME_60HZ;
            let summary = run_embed_frame_at(self, Some(self.step_now));
            assert!(summary.drew, "headless embed frame must draw");
            self.damage.last_drawn().expect("finish must record damage_drawn")
        }

        fn toggle_caret(&mut self) -> Result<KeptDraw, &'static str> {
            self.rt.update(|s, tx| {
                s.caret_on = !s.caret_on;
                tx.instant();
            });
            self.tick()
        }
    }

    impl EmbedSurface for HeadlessEmbedSurface {
        type Drawable = ();
        type Prepared = PreparedHeadless;

        fn suspended(&self) -> bool { false }
        fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.health }
        fn renderer_srgb_blend(&self) -> bool { self.renderer.srgb_blend() }
        fn rt_srgb_blend(&self) -> bool { self.rt.core().srgb_blend() }
        fn reblend(&mut self) -> bool {
            self.damage.reset();
            true
        }
        fn acquire(&mut self) -> Acquire<()> { Acquire::Ready(()) }
        fn prepare(&mut self, (): ()) -> PreparedHeadless {
            let target = EmbedDamageTarget {
                size: self.size,
                format: self.format,
                usage: self.usage,
                swap: self.swap,
                has_compositor: self.has_compositor,
                has_alpha: self.has_alpha,
            };
            self.damage.prepare(&mut self.renderer, &self.gpu, self.rt.core_mut(), target);
            self.last_was_armed = self.damage.is_armed();
            let encoder = self.gpu.device.create_command_encoder(&Default::default());
            PreparedHeadless { encoder, size: self.size }
        }
        fn compositor_animating(&self) -> bool { false }
        fn render(&mut self, prepared: &mut PreparedHeadless, _dt: f64, _update_ms: f64) -> bool {
            let clear = self.rt.core().clear_color();
            host_step::draw_ui(
                &mut self.renderer,
                &self.gpu,
                &mut prepared.encoder,
                &self.view,
                self.rt.core_mut(),
                prepared.size,
                clear,
            );
            self.damage.finish(&self.renderer);
            false
        }
        fn submit_and_present(&mut self, prepared: PreparedHeadless) -> Instant {
            self.renderer.submit(&self.gpu.queue, prepared.encoder);
            self.step_now
        }
        fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
            (&mut self.clock, self.rt.core_mut())
        }
        fn with_driver<R>(
            &mut self,
            f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R,
        ) -> R {
            let (rt, mut app) = self.rt.split_mut();
            f(&mut self.clock, rt, &mut app)
        }
    }

    #[test]
    fn embed_damage_blinking_caret_draws_partial_beside_disjoint_blur_and_resets_on_hazard() {
        let copy_and_src = rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_DST
            | rune_gpu::TextureUsages::COPY_SRC;
        let blit_and_src = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
        for usage in [copy_and_src, blit_and_src] {
            let Some(gpu) = Gpu::test_headless_or_noop().filter(|g| !g.forces_whole_frames()) else { return };
            let mut host = HeadlessEmbedSurface::new(
                gpu,
                (240, 240),
                OFFSCREEN_FORMAT,
                usage,
                true,
                CaretScene { caret_on: true, blur: true, overlap_blur: false },
            );

            // Frame 1 seeds baseline whole.
            assert_eq!(host.tick(), Err("not armed"), "frame 1 draws whole ({usage:?})");
            assert!(!host.last_was_armed);

            // Frame 2 primes without allocating retained texture; frame 3 allocates and catches up whole.
            assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole), "frame 2 primes retained ({usage:?})");
            assert!(host.last_was_armed && !host.renderer.has_retained_damage());
            assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole), "frame 3 catches up retained ({usage:?})");
            assert!(host.last_was_armed && host.renderer.has_retained_damage());

            // Frame 4 & 5 redraw only the blinking caret beside the stationary backdrop blur.
            assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial), "frame 4 draws partial ({usage:?})");
            assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial), "frame 5 draws partial ({usage:?})");

            // Moving the caret onto the blur triggers a hazard abort and resets Damage.
            host.rt.update(|s, tx| {
                s.overlap_blur = true;
                s.caret_on = !s.caret_on;
                tx.instant();
            });
            assert_eq!(host.tick(), Err("backdrop blur"), "overlapping blur must abort ({usage:?})");
            assert!(host.last_was_armed);

            // Next frame after hazard abort draws whole (unarmed) because finish() reset Damage.
            host.rt.update(|s, tx| {
                s.overlap_blur = false;
                s.caret_on = !s.caret_on;
                tx.instant();
            });
            assert_eq!(host.tick(), Err("not armed"), "post-abort frame must re-seed whole ({usage:?})");
            assert!(!host.last_was_armed);

            // Subsequent disjoint caret blinks cleanly return to Whole -> Partial.
            assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
            assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial));
        }
    }

    #[test]
    fn embed_damage_resets_on_explicit_reset_swap_resize_alpha_and_compositor() {
        let Some(gpu) = Gpu::test_headless_or_noop().filter(|g| !g.forces_whole_frames()) else { return };
        let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST;
        let mut host = HeadlessEmbedSurface::new(
            gpu,
            (240, 240),
            OFFSCREEN_FORMAT,
            usage,
            true,
            CaretScene { caret_on: true, blur: false, overlap_blur: false },
        );

        assert_eq!(host.tick(), Err("not armed"));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial));

        // Explicit reset (detach_surface / trim_memory / scale change / MetalCopySrc reconfigure).
        host.damage.reset();
        assert_eq!(host.toggle_caret(), Err("not armed"));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial));

        // Swapchain generation bump (Surface::configure on Outdated / reblend).
        host.swap += 1;
        assert_eq!(host.toggle_caret(), Err("not armed"));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial));

        // Surface resize drops stale retained texture, primes, catches up whole, then resumes partial.
        host.resize((280, 220));
        assert_eq!(host.toggle_caret(), Err("not armed"));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial));

        // Active straight-alpha pass forces whole and leaves retained behind.
        host.has_alpha = true;
        assert_eq!(host.toggle_caret(), Err("not armed"));
        host.has_alpha = false;
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial));

        // Custom compositor forces whole and leaves retained behind.
        host.has_compositor = true;
        assert_eq!(host.toggle_caret(), Err("not armed"));
        host.has_compositor = false;
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial));
    }

    #[test]
    fn embed_damage_rejects_root_blur_without_copy_src_and_resets_baseline() {
        let Some(gpu) = Gpu::test_headless_or_noop().filter(|g| !g.forces_whole_frames()) else { return };
        // Android GLES swapchain lacking COPY_SRC.
        let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT;
        let mut host = HeadlessEmbedSurface::new(
            gpu,
            (240, 240),
            OFFSCREEN_FORMAT,
            usage,
            true,
            CaretScene { caret_on: true, blur: true, overlap_blur: false },
        );

        assert_eq!(host.tick(), Err("not armed"));
        assert_eq!(host.toggle_caret(), Err("backdrop blur"));
        assert!(!host.damage.is_armed());
        // Baseline was reset on hazard abort so the following frame re-seeds whole.
        assert_eq!(host.toggle_caret(), Err("not armed"));
        assert!(!host.last_was_armed);
    }

    #[test]
    fn embed_damage_wide_color_rgba16float_uses_blit_partial_redraw() {
        let Some(gpu) = Gpu::test_headless_or_noop().filter(|g| !g.forces_whole_frames()) else { return };
        // Metal wide-color (Rgba16Float, linear blend) with framebufferOnly (RENDER_ATTACHMENT only).
        let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT;
        let mut host = HeadlessEmbedSurface::new(
            gpu,
            (240, 240),
            rune_gpu::TextureFormat::Rgba16Float,
            usage,
            false,
            CaretScene { caret_on: true, blur: false, overlap_blur: false },
        );

        assert_eq!(host.tick(), Err("not armed"));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
        assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial));
    }

    #[test]
    fn embed_damage_caret_after_blur_halo_pixel_parity_and_hidden_release() {
        let copy_and_src = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC;
        let blit_and_src = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
        let size = (200u32, 140u32);
        let read_tex = |gpu: &Gpu, tex: &rune_gpu::Texture| {
            let rb = rune_staging::Readback::new(&gpu.device, "embed-parity-rb", size.0, size.1, 4);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            rb.copy_from(&mut enc, tex);
            gpu.queue.submit([enc.finish()]);
            rb.read(&gpu.device)
        };
        for usage in [copy_and_src, blit_and_src] {
            let Some(gpu) = Gpu::test_headless().filter(|g| !g.forces_whole_frames()) else { return };
            let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            renderer.attach_gpu(&gpu);
            renderer.set_retained_damage_policy(rune_render_core::damaged::RetainedDamagePolicy::Standard);
            let mut damage = EmbedDamage::default();
            let tex = HeadlessEmbedSurface::make_texture(&gpu.device, size, OFFSCREEN_FORMAT, usage);
            let view = tex.create_view(&Default::default());
            let mut rt = Runtime::new(true, halo_caret_view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
            let target = EmbedDamageTarget { size, format: OFFSCREEN_FORMAT, usage, swap: 1, has_compositor: false, has_alpha: false };
            let draw = |renderer: &mut Renderer, damage: &mut EmbedDamage, rt: &mut Runtime<bool>, on: bool| {
                rt.update(|s, tx| { *s = on; tx.instant(); });
                rt.frame(0.0);
                damage.prepare(renderer, &gpu, rt.core_mut(), target);
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                let clear = rt.core().clear_color();
                host_step::draw_ui(renderer, &gpu, &mut enc, &view, rt.core_mut(), size, clear);
                damage.finish(renderer);
                renderer.submit(&gpu.queue, enc);
                (read_tex(&gpu, &tex), damage.last_drawn().expect("finish records drawn"))
            };
            let fresh = |rt_core: &mut RuntimeCore| {
                let mut fr = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
                fr.attach_gpu(&gpu);
                let ft = HeadlessEmbedSurface::make_texture(&gpu.device, size, OFFSCREEN_FORMAT, usage);
                let fv = ft.create_view(&Default::default());
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                let clear = rt_core.clear_color();
                host_step::draw_ui(&mut fr, &gpu, &mut enc, &fv, rt_core, size, clear);
                fr.submit(&gpu.queue, enc);
                read_tex(&gpu, &ft)
            };

            assert_eq!(draw(&mut renderer, &mut damage, &mut rt, true).1, Err("not armed"));
            assert_eq!(draw(&mut renderer, &mut damage, &mut rt, false).1, Ok(KeptDraw::Whole));
            assert!(!renderer.has_retained_damage());
            let (px_whole, d_whole) = draw(&mut renderer, &mut damage, &mut rt, true);
            assert_eq!(d_whole, Ok(KeptDraw::Whole));
            assert_eq!(px_whole, fresh(rt.core_mut()));
            assert!(renderer.has_retained_damage());

            let (px_off, d_off) = draw(&mut renderer, &mut damage, &mut rt, false);
            assert_eq!(d_off, Ok(KeptDraw::Partial));
            assert_eq!(px_off, fresh(rt.core_mut()));
            assert_ne!(px_off, px_whole, "caret pixels must change across blink");

            let (px_on, d_on) = draw(&mut renderer, &mut damage, &mut rt, true);
            assert_eq!(d_on, Ok(KeptDraw::Partial));
            assert_eq!(px_on, fresh(rt.core_mut()));

            // Mirrors hidden Android page teardown (`release_hidden_damage`): drops retained texture and re-primes cleanly.
            damage.reset();
            renderer.release_damage_retained();
            assert!(!renderer.has_retained_damage());
            assert_eq!(draw(&mut renderer, &mut damage, &mut rt, true).1, Err("not armed"));
            assert_eq!(draw(&mut renderer, &mut damage, &mut rt, false).1, Ok(KeptDraw::Whole));
            assert_eq!(draw(&mut renderer, &mut damage, &mut rt, true).1, Ok(KeptDraw::Whole));
            assert_eq!(draw(&mut renderer, &mut damage, &mut rt, false).1, Ok(KeptDraw::Partial));
        }
    }

    #[test]
    fn embed_damage_recovers_after_mid_frame_panic_even_after_reset() {
        for reset_before_retry in [false, true] {
            let Some(gpu) = Gpu::test_headless_or_noop().filter(|g| !g.forces_whole_frames()) else { return };
            let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST;
            let mut host = HeadlessEmbedSurface::new(
                gpu, (160, 120), OFFSCREEN_FORMAT, usage, true,
                CaretScene { caret_on: true, blur: false, overlap_blur: false },
            );
            assert_eq!(host.tick(), Err("not armed"));
            assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
            assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
            assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial));

            // Simulate a mid-frame panic caught by Android `jni_guard`: prepare() arms and sets `pending`, skipping finish().
            host.rt.update(|s, tx| { s.caret_on = !s.caret_on; tx.instant(); });
            host.rt.frame(0.0);
            let target = EmbedDamageTarget {
                size: host.size, format: host.format, usage: host.usage,
                swap: host.swap, has_compositor: false, has_alpha: false,
            };
            host.damage.prepare(&mut host.renderer, &host.gpu, host.rt.core_mut(), target);
            assert!(host.damage.is_armed());
            if reset_before_retry { host.damage.reset(); }

            // Next frame drains stale renderer damage state and draws whole (unarmed).
            assert_eq!(host.toggle_caret(), Err("not armed"), "reset_before_retry={reset_before_retry}");
            assert!(!host.last_was_armed);
            assert_eq!(host.toggle_caret(), Ok(KeptDraw::Whole));
            assert_eq!(host.toggle_caret(), Ok(KeptDraw::Partial));
        }
    }
}



