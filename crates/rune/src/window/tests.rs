use super::*;

#[test]
fn updates_that_change_nothing_ask_no_window_for_a_frame() {
    use crate::{App, AppSpec, el};
    let app = App::new(AppSpec::new("t", (10.0, 10.0), || 0u32, |_, _| el()));
    let (handle, shared) = (app.handle(), app.shared.clone());
    let mut rt = Runtime::new(0u32, |_, _| el(), (10.0, 10.0), crate::Env::default());
    rt.frame(0.0);
    // As `Host::drain`, for 100 timer ticks that found nothing new.
    for _ in 0..100 {
        handle.update_if(|_, _| false);
        let mut requests = shared.take();
        let mut updated = false;
        for f in std::mem::take(&mut requests.updates) { updated |= rt.update_if(f); }
        let quiet = !updated && requests.only_updates() && !rt.patch_pending() && !rt.needs_commit();
        for (launcher, visible) in [(false, true), (true, true), (true, false), (false, false)] {
            let work = WakeWork::of(WakeFacts { window: true, launcher, visible, was_shown: visible, changed: updated, quiet, ..WakeFacts::default() }, || false);
            assert_eq!(work, WakeWork::Nothing, "launcher {launcher} visible {visible}");
        }
    }
    handle.update_if(|_, _| false);
    handle.wake();
    assert!(!shared.take().only_updates(), "`wake` still runs a shown window's poll");
    handle.update_if(|_, _| false);
    setup_waker(&shared.core)();
    assert!(!shared.take().only_updates(), "so does `setup`'s waker");
    assert_eq!(WakeWork::of(WakeFacts { window: true, visible: true, was_shown: true, ..WakeFacts::default() }, || false), WakeWork::Paint);
    assert_eq!(WakeWork::of(WakeFacts { window: true, launcher: true, changed: true, ..WakeFacts::default() }, || false), WakeWork::HiddenFrame);
}

/// A stream of updates that change nothing, faster than a frame, on a host that neither polls
/// nor draws for them, doesn't push back a due timer, and one's own `wake_after(ZERO)` after
/// idle is due at once.
#[test]
fn updates_that_change_nothing_do_not_delay_due_timers() {
    let mut rt = Runtime::new(0u32, |_, _| crate::el(), (10.0, 10.0), crate::Env::default());
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);
    // A second idle since that frame.
    rt.wall_start = rt.wall_start.map(|t| t - Duration::from_secs(1));
    let polled = rt.polled_at();
    rt.update_if(|_, tx| { tx.wake_after(Duration::ZERO); false });
    rt.schedule_pending_wakes();
    let due = timer_deadline(&rt).expect("armed");
    assert!(due <= crate::time::now(), "due now, not a frame interval from now");
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(2));
        rt.update_if(|_, _| false);
        rt.schedule_pending_wakes();
        assert_eq!(timer_deadline(&rt), Some(due));
    }
    assert_eq!(rt.polled_at(), polled, "the clock stays at the last poll");
}

/// `wake_after(Duration::ZERO)` from the poll: a running display link takes it as the next
/// frame; any host without one waits a frame interval from the poll, never `now`.
#[test]
fn a_timer_asking_for_the_next_frame_waits_a_frame_without_a_display_link() {
    fn poll(polls: &mut u32, _: f64, tx: &mut Tx) -> bool { *polls += 1; tx.wake_after(Duration::ZERO); false }
    let mut rt = Runtime::new(0u32, |_, _| crate::el(), (10.0, 10.0), crate::Env::default());
    rt.poll = Some(poll);
    let start = crate::time::now() - Duration::from_secs(1);
    rt.wall_start = Some(start);
    rt.frame(0.0);
    assert_eq!(rt.state, 1);
    let due = wall_wake_deadline(&rt).expect("armed");
    let polled = start + Duration::from_secs_f64(rt.polled_at());
    assert!(due <= polled + Duration::from_micros(1), "due at once on the runtime's clock");
    let wait = timer_deadline(&rt).expect("armed");
    assert!(wait >= polled + TIMER_FRAME - Duration::from_micros(1) && wait <= polled + TIMER_FRAME + Duration::from_micros(1));
    assert!(timer_wants_frame(&rt, Some(polled + Duration::from_millis(8))), "a paced surface draws it next tick");
    assert!(!timer_wants_frame(&rt, None), "an unpaced one doesn't keep the loop turning");
    // A timer longer than a frame keeps its own time.
    let mut rt = Runtime::new(0u32, |_, _| crate::el(), (10.0, 10.0), crate::Env::default());
    rt.wall_start = Some(start);
    rt.update(|_, tx| tx.wake_after(Duration::from_millis(100)));
    rt.frame(0.0);
    assert_eq!(timer_deadline(&rt), wall_wake_deadline(&rt));
}

#[test]
fn a_frame_that_draws_the_same_pixels_is_the_same() {
    use crate::{Color, el};
    fn view(n: &u32, _: &mut crate::Cx<u32>) -> crate::El {
        el().key("root").size(200.0, 100.0).child(el().key("box").size(40.0 + *n as f32, 40.0).fill(Color { r: 0.3, g: 0.5, b: 0.9, a: 1.0 }))
    }
    let mut rt = Runtime::new(0u32, view, (200.0, 100.0), crate::Env::new(false, 2.0));
    rt.frame(0.0);
    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        width: 400,
        height: 200,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let mut presented = None;
    Presented::record(&mut presented, &rt, &config, false);
    let p = presented.as_ref().unwrap();

    // A poll that says it changed state, but the view draws the same.
    rt.update(|_, _| {});
    rt.frame(0.0);
    assert!(p.same(&rt, &config), "a rebuild that draws the same pixels presents nothing");

    let resized = wgpu::SurfaceConfiguration { width: 402, ..config.clone() };
    assert!(!p.same(&rt, &resized), "a resized surface draws again");
    rt.text.atlas.dirty = Some((0, 1));
    assert!(!p.same(&rt, &config), "a glyph upload draws again");
    rt.text.atlas.dirty = None;

    // A GPU-filled glyph advances `rasterized` and queues a fill without marking CPU rows dirty.
    // Select an outline-drawn mode explicitly: macOS defaults to `FontSmoothing::On` (CPU masks).
    rt.text.set_font_smoothing(crate::FontSmoothing::WindfoilChromium);
    rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    let mut quads = Vec::new();
    let rasterized_before = rt.text.atlas.rasterized();
    rt.text.glyphs("A", crate::TextStyle::new(16.0, 400.0), 2.0, [0.0, 0.0], &mut quads);
    assert!(rt.text.atlas.rasterized() > rasterized_before, "expected glyph rasterization");
    assert!(rt.text.atlas.dirty.is_none(), "GPU-filled masks leave CPU rows clean");
    assert!(!p.same(&rt, &config), "a GPU-filled glyph draws again without dirty CPU rows");
    // Even after the renderer drains the queued fills, the presented frame predates the glyph work.
    assert!(!rt.text.atlas.take_fills().is_empty(), "expected queued GPU fill");
    assert!(!p.same(&rt, &config), "glyphs rasterized since the presented frame draw again even after fills drain");

    // Re-record on the drained atlas, then re-queue a fill without advancing counters or dirty rows.
    Presented::record(&mut presented, &rt, &config, false);
    let p = presented.as_ref().unwrap();
    assert!(p.same(&rt, &config));
    rt.text.atlas.rows_uploaded(0, (0, crate::text::ATLAS_SIZE));
    assert!(rt.text.atlas.dirty.is_none());
    assert!(!p.same(&rt, &config), "queued GPU fills draw again even when counters and dirty rows match");
    assert!(!rt.text.atlas.take_fills().is_empty());
    assert!(p.same(&rt, &config), "draining the queued fills restores match");

    // An atlas page eviction advances `resets` and clears `dirty`, without advancing `rasterized`.
    const ICON: crate::text::Icon = crate::text::Icon {
        name: "box",
        view: 16.0,
        body: r#"<rect x="1" y="1" width="14" height="14" fill="currentColor"/>"#,
    };
    for px in [1500, 1501, 1502] {
        assert!(rt.text.icon_quad(&ICON, px, [0.0, 0.0]).is_some());
    }
    // End the burst frame (zeroing `live_texels` while keeping the overflow page), then record.
    rt.text.begin_frame();
    rt.text.atlas.dirty = None;
    for page in &mut rt.text.atlas.pages { page.dirty = None; }
    let _ = rt.text.atlas.take_fills();
    Presented::record(&mut presented, &rt, &config, false);
    let p = presented.as_ref().unwrap();
    let (rasterized_before, resets_before) = (rt.text.atlas.rasterized(), rt.text.atlas.resets());
    rt.text.begin_frame();
    assert!(rt.text.atlas.resets() > resets_before, "expected atlas page eviction");
    assert_eq!(rt.text.atlas.rasterized(), rasterized_before);
    assert!(rt.text.atlas.dirty.is_none() && rt.text.atlas.pages.iter().all(|pg| pg.dirty.is_none()));
    assert!(!p.same(&rt, &config), "an atlas reset draws again even with dirty cleared");

    rt.update(|n, _| *n = 8);
    rt.settle_all();
    rt.frame(0.0);
    assert!(!p.same(&rt, &config), "a change on screen draws again");
}

/// A timer frame that draws the same pixels still takes its drawable while a poll steps on the
/// display link (`wake_after(ZERO)`): skipping it would stop the link and the steps with it.
#[test]
fn a_timer_frame_that_draws_the_same_still_draws_while_a_poll_steps() {
    fn poll(step: &mut bool, _: f64, tx: &mut Tx) -> bool {
        tx.wake_after(if *step { Duration::ZERO } else { Duration::from_secs(5) });
        false
    }
    let mut rt = Runtime::new(false, |_, _| crate::el().size(20.0, 20.0), (20.0, 20.0), crate::Env::default());
    rt.poll = Some(poll);
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);
    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        width: 20,
        height: 20,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let mut presented = None;
    Presented::record(&mut presented, &rt, &config, false);
    let p = presented.as_ref().unwrap();
    let next_tick = Some(crate::time::now() + Duration::from_millis(8));
    assert!(p.unchanged(&rt, &config, false, next_tick), "a slow timer leaves the drawable");
    rt.state = true;
    rt.frame(0.0);
    assert!(p.same(&rt, &config));
    assert!(!p.unchanged(&rt, &config, false, next_tick), "a step due by the next tick draws");
    assert!(p.unchanged(&rt, &config, false, None), "without a running link the timer paces it");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn launch_frames_hold_two_drawables_until_the_window_rests() {
    let mut config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        width: 1960,
        height: 1520,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let t0 = crate::time::now();
    let mut launch = LaunchDrawables::cap(&mut config);
    assert!(launch.is_capped());
    assert_eq!(config.desired_maximum_frame_latency, 1, "Metal makes latency + 1 drawables");
    assert_eq!(launch.settle(false, t0), None);
    assert_eq!(launch.settle(false, t0 + Duration::from_millis(500)), None, "frames back to back stay capped");
    assert_eq!(launch.settle(true, t0 + Duration::from_millis(600)), Some(2), "resting restores the configured latency");
    assert!(!launch.is_capped());
    assert_eq!(launch.settle(true, t0 + Duration::from_millis(700)), None, "once");
    assert_eq!(launch.settle(false, t0 + Duration::from_secs(5)), None);

    // A window that never rests gets its third drawable after its first second on screen.
    config.desired_maximum_frame_latency = 2;
    let mut launch = LaunchDrawables::cap(&mut config);
    let shown = t0 + Duration::from_secs(3);
    assert_eq!(launch.settle(false, shown), None, "the second counts from the first frame on screen");
    assert_eq!(launch.settle(false, shown + Duration::from_millis(999)), None);
    assert_eq!(launch.settle(false, shown + LaunchDrawables::LAUNCH), Some(2));

    // Nothing to restore when the configuration already asks for two (explicit `.frame_latency(1)`).
    config.desired_maximum_frame_latency = 1;
    let mut launch = LaunchDrawables::cap(&mut config);
    assert!(!launch.is_capped());
    assert_eq!(config.desired_maximum_frame_latency, 1);
    assert_eq!(launch.settle(true, t0), None);

    // Lowering target to 1 during launch cancels the pending bump without reconfiguring.
    config.desired_maximum_frame_latency = 2;
    let mut launch = LaunchDrawables::cap(&mut config);
    assert_eq!(launch.sync_target(1, 1), None, "already capped at 1 drawable latency");
    assert!(!launch.is_capped());
    assert_eq!(launch.settle(true, t0), None, "does not bump to 3 drawables after target drops to 1");

    // Changing target once steady requests a single reconfigure only on change.
    assert_eq!(launch.sync_target(1, 1), None, "same latency is a no-op");
    assert_eq!(launch.sync_target(2, 1), Some(2), "target 1 -> 2 bumps to 3 drawables");
    assert_eq!(launch.sync_target(2, 2), None, "steady target 2 is a no-op");
    assert_eq!(launch.sync_target(1, 2), Some(1), "target 2 -> 1 drops back to 2 drawables");
    assert_eq!(launch.sync_target(0, 2), Some(1), "clamps below 1");
    assert_eq!(launch.sync_target(9, 1), Some(2), "clamps above 2");

    // Keeping target 2 during launch preserves the temporary cap until settle.
    config.desired_maximum_frame_latency = 2;
    let mut launch = LaunchDrawables::cap(&mut config);
    assert_eq!(launch.sync_target(2, 1), None);
    assert!(launch.is_capped());
    assert_eq!(launch.settle(true, t0), Some(2));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_requested_frame_latency_only_lowers_the_default() {
    use crate::window::surface::{
        ALLOW_FRAME_LATENCY, FRAME_LATENCY, effective_frame_latency, frame_latency,
        frame_latency_for_refresh,
    };

    let expected_allow = cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        all(unix, not(target_os = "android")),
    ));
    assert_eq!(
        ALLOW_FRAME_LATENCY, expected_allow,
        "ALLOW_FRAME_LATENCY must be true on macOS, iOS, Windows, and desktop Unix/Linux and false on Android",
    );

    // Platforms that honour frame_latency (macOS, iOS, Windows, and desktop Unix/Linux) keep
    // default_latency (2) when unset across every refresh rate, including 60 Hz, so ordinary
    // windows, iOS views, and animating overlays never regress to 2-buffer serialization cliffs.
    for hz in [24.0, 48.0, 59.94, 60.0, 65.0, 75.0, 90.0, 120.0, 144.0, 240.0] {
        assert_eq!(effective_frame_latency(None, true, 2, Some(hz)), 2, "unset at {hz} Hz keeps default 2");
    }
    for unknown in [None, Some(0.0), Some(-60.0), Some(f64::NAN), Some(f64::INFINITY), Some(f64::NEG_INFINITY)] {
        assert_eq!(effective_frame_latency(None, true, 2, unknown), 2, "unset at {unknown:?} keeps default 2");
    }

    // Explicit requests are honoured on macOS, iOS, Windows, and desktop Unix/Linux (clamped to 1..=2).
    for refresh in [None, Some(60.0), Some(120.0)] {
        assert_eq!(effective_frame_latency(Some(0), true, 2, refresh), 1, "clamps 0 up to 1 ({refresh:?})");
        assert_eq!(effective_frame_latency(Some(1), true, 2, refresh), 1, "Some(1) honours 1 ({refresh:?})");
        assert_eq!(effective_frame_latency(Some(2), true, 2, refresh), 2, "Some(2) honours 2 ({refresh:?})");
        assert_eq!(effective_frame_latency(Some(3), true, 2, refresh), 2, "clamps above 2 down to 2 ({refresh:?})");
        assert_eq!(effective_frame_latency(Some(u32::MAX), true, 2, refresh), 2);
    }

    // Platforms that ignore frame_latency (Android) keep default_latency for every request.
    for refresh in [None, Some(60.0), Some(120.0)] {
        for req in [None, Some(0), Some(1), Some(2), Some(3), Some(u32::MAX)] {
            assert_eq!(effective_frame_latency(req, false, 2, refresh), 2, "Android ignores ({req:?}, {refresh:?})");
            assert_eq!(effective_frame_latency(req, false, 1, refresh), 1, "honours_request=false keeps default ({req:?}, {refresh:?})");
        }
    }

    // Host platform helpers match effective_frame_latency.
    assert_eq!(FRAME_LATENCY, 2);
    assert_eq!(frame_latency(None), FRAME_LATENCY);
    assert_eq!(frame_latency_for_refresh(None, Some(60.0)), FRAME_LATENCY);
    assert_eq!(frame_latency_for_refresh(None, Some(120.0)), FRAME_LATENCY);
    let expected_one = if ALLOW_FRAME_LATENCY { 1 } else { FRAME_LATENCY };
    assert_eq!(frame_latency(Some(0)), expected_one);
    assert_eq!(frame_latency(Some(1)), expected_one);
    assert_eq!(frame_latency(Some(2)), FRAME_LATENCY);
    assert_eq!(frame_latency(Some(9)), FRAME_LATENCY);

    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "windows"))]
    {
        assert_eq!(FRAME_LATENCY, 2);
        assert!(ALLOW_FRAME_LATENCY);
        assert_eq!(frame_latency(None), 2);
        assert_eq!(frame_latency(Some(0)), 1);
        assert_eq!(frame_latency(Some(1)), 1);
        assert_eq!(frame_latency(Some(2)), 2);
        assert_eq!(frame_latency(Some(3)), 2);
    }
}

/// The poll's timer on the runtime's logical clock.
const COMP_PERIOD: Duration = Duration::from_secs(5);

fn still(polls: &mut u32, _: f64, tx: &mut Tx) -> bool { *polls += 1; tx.wake_after(COMP_PERIOD); false }
fn every_third(polls: &mut u32, _: f64, tx: &mut Tx) -> bool { *polls += 1; tx.wake_after(COMP_PERIOD); (*polls).is_multiple_of(3) }
fn changed(polls: &mut u32, _: f64, tx: &mut Tx) -> bool { *polls += 1; tx.wake_after(COMP_PERIOD); true }

/// A compositor whose `animating` follows a shared flag, as one driven by app state.
struct FlagComp(std::rc::Rc<std::cell::Cell<bool>>);

impl crate::Compositor<u32> for FlagComp {
    fn render(&mut self, f: &mut crate::Frame<'_, u32>) { f.draw_ui(); }
    fn animating(&self) -> bool { self.0.get() }
}

/// A window as the host runs it, with or without a compositor, counting its frames.
struct CompHost {
    rt: Runtime<u32>,
    presented: Option<Presented>,
    config: wgpu::SurfaceConfiguration,
    idle: bool,
    comp: Option<Box<dyn crate::Compositor<u32>>>,
    /// Whether `comp` animates.
    comp_animates: std::rc::Rc<std::cell::Cell<bool>>,
    frames: u32,
    /// Called where `draw` calls it.
    reports: crate::frame::encoded::FrameReports,
}

impl CompHost {
    /// The first frame draws before `poll` is set, so one timer is armed at a time.
    fn new(comp: Option<bool>, poll: fn(&mut u32, f64, &mut Tx) -> bool) -> Self {
        fn view(_: &u32, _: &mut crate::Cx<u32>) -> crate::El { crate::el().key("box").size(20.0, 20.0).fill(crate::Color::WHITE) }
        let mut rt = Runtime::new(0u32, view, (20.0, 20.0), crate::Env::default());
        rt.frame.set_test_clock(crate::ManualClock::new(1.0 / crate::frame::clock::RESUME_STEP));
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            width: 20,
            height: 20,
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: wgpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: Default::default(),
        };
        let comp_animates = std::rc::Rc::new(std::cell::Cell::new(comp == Some(true)));
        let comp = comp.map(|_| Box::new(FlagComp(comp_animates.clone())) as Box<dyn crate::Compositor<u32>>);
        let mut host = Self { rt, presented: None, config, idle: false, comp, comp_animates, frames: 0, reports: Default::default() };
        host.frame(false);
        host.rt.poll = Some(poll);
        host.frame(false);
        host
    }

    /// As `draw`: a quiet frame (only a timer asked for it) that draws what's on screen presents
    /// nothing, unless a compositor draws it. Returns whether it presented.
    fn frame(&mut self, quiet: bool) -> bool {
        let started = crate::time::now();
        self.rt.frame.test_clock_mut().unwrap().step();
        let animating = self.rt.frame(crate::frame::clock::RESUME_STEP);
        let update_ms = started.elapsed().as_secs_f64() * 1000.0;
        if quiet && self.comp.is_none() && self.presented.as_ref().is_some_and(|p| p.unchanged(&self.rt, &self.config, animating, None)) {
            self.reports.unchanged(None);
            return false;
        }
        let moving = animating || composing(self.comp.as_deref());
        let encoded = self.reports.stamp();
        self.idle = Presented::settle(&mut self.presented, &self.rt, &self.config, moving, None, true, self.comp.is_some());
        self.frames += 1;
        self.reports.drawn(encoded, None, started, update_ms);
        true
    }

    /// As `new_events` at a due timer: a resting window polls first and asks for a frame only
    /// when that poll changed something. Returns whether it presented.
    fn timer_wake(&mut self) -> bool {
        let due = self.rt.wake_deadline().expect("a timer is armed");
        // Advance host time, not rt.clock: rests() still examines the last poll's time.
        let clock = self.rt.frame.test_clock_mut().unwrap();
        clock.seek(clock.now().max(due));
        let rests = self.idle && !composing(self.comp.as_deref()) && Presented::is_valid(&self.presented);
        let frame = match rests.then(|| self.rt.resting_wake()).flatten() {
            Some(stale) => {
                let frame = stale || self.rt.stale();
                self.rt.resting_wake_frame(frame);
                frame
            }
            None => true,
        };
        frame && self.frame(true)
    }
}

#[test]
fn a_still_compositor_s_window_rests_and_polls_its_timers_first() {
    let mut host = CompHost::new(Some(false), still);
    assert!(host.idle && Presented::is_valid(&host.presented), "a still compositor lets the window rest");
    let (frames, commits, polls) = (host.frames, host.rt.stats.commits, host.rt.state);
    for _ in 0..8 { assert!(!host.timer_wake(), "a poll that returns false builds and presents nothing"); }
    assert_eq!(host.frames, frames);
    assert_eq!(host.rt.stats.commits, commits, "and runs no view");
    assert_eq!(host.rt.state, polls + 8, "each timer still polls");
}

#[test]
fn a_still_compositor_s_poll_that_changes_something_gets_one_frame() {
    let mut host = CompHost::new(Some(false), every_third);
    let (frames, polls) = (host.frames, host.rt.state);
    let drew = (0..6).filter(|_| host.timer_wake()).count();
    let changes = (polls + 1..=polls + 6).filter(|p| p % 3 == 0).count();
    assert_eq!(drew, changes, "one frame for each poll that returns true");
    assert_eq!(host.frames - frames, changes as u32);
    assert_eq!(host.rt.state, polls + 6, "one poll a wake: the frame doesn't poll again");
}

#[test]
fn an_animating_compositor_draws_every_frame() {
    let mut host = CompHost::new(Some(true), still);
    assert!(!host.idle && !Presented::is_valid(&host.presented), "an animating compositor never rests");
    let (frames, polls) = (host.frames, host.rt.state);
    for _ in 0..5 { assert!(host.timer_wake()); }
    assert_eq!(host.frames - frames, 5);
    assert_eq!(host.rt.state, polls + 5, "the frames poll");
}

#[test]
fn a_compositor_s_frame_never_counts_as_unchanged() {
    let mut host = CompHost::new(Some(false), still);
    host.rt.update(|_, _| {});
    host.rt.frame(crate::frame::clock::RESUME_STEP);
    let p = host.presented.as_ref().unwrap();
    assert!(!p.same(&host.rt, &host.config), "the same instances may composite differently");
    assert!(!p.unchanged(&host.rt, &host.config, false, None));
    // A changed poll's quiet frame presents.
    let mut host = CompHost::new(Some(false), changed);
    assert!(host.idle && Presented::is_valid(&host.presented));
    assert!(host.timer_wake(), "a poll that changed nothing on screen still presents a compositor's frame");

    // Without a compositor, the same frame presents nothing.
    let mut host = CompHost::new(None, still);
    host.rt.poll = Some(changed);
    let frames = host.frames;
    assert!(!host.timer_wake());
    assert_eq!(host.frames, frames);
}

#[test]
fn a_compositor_that_starts_animating_while_the_window_rests_draws_its_next_timer() {
    let mut host = CompHost::new(Some(false), still);
    assert!(!host.timer_wake());
    host.comp_animates.set(true);
    assert!(host.timer_wake(), "a due timer draws once the compositor animates");
    assert!(!host.idle && !Presented::is_valid(&host.presented), "and the window stops resting");
    host.comp_animates.set(false);
    assert!(host.timer_wake());
    assert!(!host.timer_wake(), "still again, it rests");
}

#[test]
fn a_frame_that_leaves_work_for_the_next_does_not_settle() {
    let mut host = CompHost::new(Some(false), still);
    assert!(host.idle);
    // The compositor invalidated the view while drawing, as one ending its own motion may.
    host.rt.invalidate();
    let idle = Presented::settle(&mut host.presented, &host.rt, &host.config, false, None, true, true);
    assert!(!idle && !Presented::is_valid(&host.presented), "a frame with a commit pending isn't idle");
    host.frame(false);
    assert!(host.idle && Presented::is_valid(&host.presented), "the frame that commits it settles");
    // A frame the window may not rest on (hidden, or a trace counting frames) records nothing.
    let idle = Presented::settle(&mut host.presented, &host.rt, &host.config, false, None, false, true);
    assert!(idle && !Presented::is_valid(&host.presented));
}

/// The same frames, timers and settling with `App::on_frame_encoded` as without: a window
/// reports what it decided and nothing it decides reads the reports.
#[test]
fn reporting_frames_changes_no_frame_skip_or_redraw() {
    #[allow(clippy::type_complexity)]
    fn run(hook: bool) -> (Vec<(bool, bool, bool, bool, u32)>, u64, u32, Vec<crate::FrameOutcome>) {
        let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = log.clone();
        let mut host = CompHost::new(None, every_third);
        let hook = hook.then(|| Box::new(move |f: &crate::FrameEncoded| sink.borrow_mut().push(f.outcome())) as crate::frame::encoded::OnFrameEncoded);
        host.reports = crate::frame::encoded::FrameReports::new(hook, Some("main"));
        let mut steps = Vec::new();
        for i in 0..12 {
            let presented = if i % 5 == 0 { host.frame(false) } else { host.timer_wake() };
            steps.push((presented, host.idle, host.rt.stale(), host.rt.wake_deadline().is_some(), host.frames));
        }
        let outcomes = log.borrow().clone();
        (steps, host.rt.stats.commits, host.rt.state, outcomes)
    }
    let (plain, plain_commits, plain_polls, none) = run(false);
    let (hooked, hooked_commits, hooked_polls, outcomes) = run(true);
    assert_eq!(plain, hooked);
    assert_eq!((plain_commits, plain_polls), (hooked_commits, hooked_polls));
    assert!(none.is_empty());
    assert!(outcomes.contains(&crate::FrameOutcome::Drawn) && outcomes.contains(&crate::FrameOutcome::Unchanged), "{outcomes:?}");
    let drawn = outcomes.iter().filter(|o| **o == crate::FrameOutcome::Drawn).count() as u32;
    assert_eq!(drawn, hooked.last().unwrap().4 - 2, "one Drawn per presented frame after the two `new` drew");
}

#[test]
fn hidden_pace_renders_a_change_at_once_then_at_most_every_refresh() {
    let t0 = crate::time::now();
    let mut pace = HiddenPace::default();
    assert!(pace.changed(t0), "the first change renders at once");
    pace.rendered(t0);
    assert_eq!(pace.deadline(), None);
    assert!(!pace.changed(t0 + Duration::from_millis(100)));
    assert!(!pace.changed(t0 + Duration::from_millis(200)));
    assert_eq!(pace.deadline(), Some(t0 + HIDDEN_REFRESH), "later ones wait for one render");
    assert!(!pace.take_due(t0 + Duration::from_millis(249)));
    assert!(pace.take_due(t0 + HIDDEN_REFRESH));
    assert_eq!(pace.deadline(), None, "a due render asked for doesn't wake the loop again");
    assert!(pace.changed(t0 + HIDDEN_REFRESH));
    pace.rendered(t0 + HIDDEN_REFRESH);
    assert_eq!(pace.deadline(), None);
    assert!(pace.changed(t0 + Duration::from_secs(5)), "after a quiet spell, at once again");
    pace.reset();
    assert!(pace.changed(t0 + Duration::from_secs(5)));
}

#[test]
fn missed_frames_never_poll() {
    use wgpu::CurrentSurfaceTexture as S;
    let now = crate::time::now();
    for status in [S::Occluded, S::Timeout, S::Outdated, S::Lost, S::Validation] {
        let missed = Missed::of(status).expect_err("a miss");
        for paced in [false, true] {
            for wait in [Duration::ZERO, OCCLUDED_RETRY, Duration::from_secs(60)] {
                let mut backoff = Backoff::seeded(wait, TIMEOUT_RETRY);
                backoff.step(BackoffEvent::Missed { missed, paced, now });
                // A retry deadline at or before now would spin like a poll.
                let flow = match backoff.deadline() {
                    Some(at) => { assert!(at > now, "{missed:?} retries later, not now"); ControlFlow::WaitUntil(at) }
                    None => ControlFlow::Wait,
                };
                assert_ne!(flow, ControlFlow::Poll, "{missed:?} (paced: {paced}) must not poll");
            }
        }
    }
    let occluded = |wait| {
        let mut backoff = Backoff::seeded(wait, TIMEOUT_RETRY);
        backoff.step(BackoffEvent::Missed { missed: Missed::Occluded, paced: true, now });
        backoff.deadline()
    };
    assert_eq!(occluded(Duration::ZERO), Some(now + OCCLUDED_RETRY), "the safety net is slow");
    assert_eq!(occluded(Duration::from_secs(60)), Some(now + OCCLUDED_MAX));
    let miss = |backoff: &mut Backoff, missed| {
        backoff.step(BackoffEvent::Missed { missed, paced: true, now });
        backoff.deadline()
    };
    let mut backoff = Backoff::default();
    assert_eq!(miss(&mut backoff, Missed::Timeout), None, "a running display link retries on its tick");
    assert_eq!(miss(&mut backoff, Missed::Outdated), Some(now + OCCLUDED_RETRY));
    assert_eq!(miss(&mut backoff, Missed::Occluded), Some(now + OCCLUDED_RETRY), "an occluded miss waits its backoff");
    assert_eq!(miss(&mut backoff, Missed::Occluded), Some(now + OCCLUDED_RETRY * 2), "and backs off");
    assert_eq!(miss(&mut backoff, Missed::Outdated), Some(now + OCCLUDED_RETRY), "other misses leave the backoff");
    assert_eq!(miss(&mut backoff, Missed::Occluded), Some(now + OCCLUDED_RETRY * 4), "which carries on");
}

/// A shown window's due timer asks for a frame. On Wayland a surface that is covered before its
/// frame callback fires withholds `RedrawRequested`, and the same overdue timer would turn the
/// loop at once for a frame that can't come. The host waits out the bound, then runs the timer
/// covered; its next one is ahead, so the loop sleeps.
#[test]
fn a_timer_frame_that_never_comes_runs_its_timer_covered_instead_of_spinning() {
    #[derive(Default)]
    struct Due { polls: u32 }
    fn poll(app: &mut Due, _: f64, tx: &mut Tx) -> bool {
        app.polls += 1;
        tx.wake_after(Duration::from_millis(100));
        true
    }
    let mut rt = Runtime::new(Due::default(), |_, _| crate::el().size(20.0, 20.0), (20.0, 20.0), crate::Env::default());
    rt.poll = Some(poll);
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);
    // A change since that frame, as a `wake` whose poll it hasn't drawn leaves it.
    rt.invalidate();
    assert!(rt.stale() && !rt.rests(), "the window doesn't rest: its frame is still to come");
    // As `new_events` at the timer, which is due by the time the loop runs for it.
    let due = timer_deadline(&rt).expect("a timer is armed");
    rt.wall_start = rt.wall_start.map(|t| t - due.saturating_duration_since(crate::time::now()) - Duration::from_millis(1));
    let now = crate::time::now();
    assert!(timer_deadline(&rt).expect("armed") <= now, "the timer is due: this is what turned the loop");

    let mut frame = TimerFrame::default();
    frame.asked_quiet(now);
    assert_eq!(frame.wait(timer_deadline(&rt), now), Some(now + TIMER_FRAME_STALL),
        "the frame the timer asked for keeps the loop asleep until the bound");
    assert!(!frame.stalled(now + TIMER_FRAME_STALL - Duration::from_millis(1)));
    assert!(frame.stalled(now + TIMER_FRAME_STALL), "after the bound the timer runs covered");

    let polls = rt.state.polls;
    covered_step(&mut rt);
    assert_eq!(rt.state.polls, polls + 1, "the due timer polled");
    let next = timer_deadline(&rt).expect("its next timer is armed");
    assert!(next > crate::time::now(), "the next timer is ahead: {next:?}");
    // The covered step takes the frame's place, and a timer still ahead keeps its own time.
    frame.drawn();
    frame.asked_quiet(crate::time::now());
    assert_eq!(frame.wait(timer_deadline(&rt), crate::time::now()), Some(next), "the loop sleeps until its next timer");
    frame.drawn();
    assert!(!frame.stalled(now + TIMER_FRAME_STALL), "a frame that comes clears it");
}

#[test]
fn a_window_s_first_updates_can_register_on_a_later_window() {
    use crate::{App, AppSpec, MenuItem, el};
    type S = Vec<String>;
    let apps: Vec<App<S>> = ["first", "second"].map(|title| App::new(AppSpec::new(title, (10.0, 10.0), Vec::new, |_, _| el()))).into();
    let second = apps[1].handle();
    apps[0].handle().update(move |s: &mut S, _| {
        s.push(format!("{:?}", second.register_shortcut("ctrl+alt+shift+f18".parse().unwrap(), |_, _| {}).map(|_| ())));
        s.push(format!("{:?}", second.set_menu([MenuItem::new("Item", |_: &mut S, _| {})])));
    });
    // As Host::new and Host::resumed: attach the guards, then drain the first updates.
    let hosts = start_all(apps, |_, app| {
        let shortcuts = crate::shortcuts::Guard::attach(&app.shared, Arc::new(|| {}), true, false);
        let menus = crate::native_menu::MenuGuard::attach(&app.shared, true);
        Some((app, shortcuts, menus, S::new()))
    }, |(app, _, _, state)| for f in app.shared.take().updates { f(state, &mut Tx::default()); });
    assert_eq!(hosts[0].as_ref().unwrap().3, ["Ok(())", "Ok(())"]);
}

/// A chord pressed before launch, then another thread's update that reads what the press did:
/// the startup batch runs the press first, on this host's state.
#[test]
fn a_shortcut_pressed_before_launch_runs_before_the_updates_queued_after_it() {
    use crate::{App, AppSpec, el};
    type S = Vec<String>;
    const CHORD: &str = "ctrl+alt+shift+f19";
    let app: App<S> = App::new(AppSpec::new("startup", (10.0, 10.0), Vec::new, |_, _| el()))
        .global_shortcut(CHORD, |s: &mut S, _| s.push("pressed".into()));
    // As Host::new: the guard attaches and registers the App's shortcuts.
    let shortcuts = crate::shortcuts::Guard::attach(&app.shared, Arc::new(|| {}), true, false);
    // The press, queued as the backend's sink queues it, on the thread that owns the engine.
    app.shared.shortcuts.fire(&CHORD.parse().unwrap()).unwrap();
    let handle = app.handle();
    std::thread::spawn(move || handle.update(|s: &mut S, _| { let seen = s.len(); s.push(format!("saw {seen}")); })).join().unwrap();
    // As Host::resume.
    let mut state = S::new();
    host::events::startup_updates(&app.shared, &shortcuts, |f| { f(&mut state, &mut Tx::default()); });
    assert_eq!(state, ["pressed", "saw 1"], "the press ran first, in the startup batch");
    assert!(app.shared.take().updates.is_empty(), "nothing waits for a later drain");
}

#[test]
fn drag_region_policy_preserves_titled_windows_and_panels() {
    for enabled in [false, true] {
        for full_size in [false, true] {
            let chrome = Chrome { drag_regions: enabled, full_size_content: full_size, ..Chrome::DEFAULT };
            assert_eq!(uses_drag_regions(chrome, false, false), enabled && full_size);
            assert_eq!(uses_drag_regions(chrome, true, false), enabled);
            assert!(!uses_drag_regions(chrome, false, true));
            assert!(!uses_drag_regions(chrome, true, true));
        }
    }
}
