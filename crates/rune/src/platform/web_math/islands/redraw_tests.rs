//! Regression tests for shared-state sibling island unchanged-frame skipping and selector-style
//! `App::redraw_when` / `WebIsland::redraw_when` invalidation gating (#6749).

use std::sync::Arc;
use std::time::Duration;

use super::{SharedIslandDefaults, SharedIslandRuntime};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire, FrameHost, Gate, RenderPrep, StepInfo};
use crate::platform::web_math::handover_machine::should_redraw_after_gpu_check;
use crate::platform::web_math::{WebDrawKind, should_record_presented, start_web_runtime, web_frame_gate};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::Presented;
use crate::{App, AppHandle, AppSpec, Color, Cx, El, Env, Tracked, Tx, WebIsland, col, el, row, text};

#[derive(Default)]
struct ThreeFieldState {
    a: u32,
    b: u32,
    c: u32,
}

fn plain_rows(n: u32, name: &str) -> El {
    let mut c = col().w(480.0).h(320.0).padding(16.0).gap(2.0).fill(Color::WHITE);
    for i in 0..8 {
        c = c.child(
            row()
                .key(format!("{name}-{i}"))
                .h(28.0)
                .child(text(format!("{name} = {n}, row {i}")).color(Color::BLACK)),
        );
    }
    c
}

fn view_plain_a(s: &ThreeFieldState, _cx: &mut Cx<ThreeFieldState>) -> El {
    plain_rows(s.a, "a")
}

fn view_plain_b(s: &ThreeFieldState, _cx: &mut Cx<ThreeFieldState>) -> El {
    plain_rows(s.b, "b")
}

struct TrackedThreeFieldState {
    a: Tracked<u32>,
    b: Tracked<u32>,
    c: Tracked<u32>,
}

impl Default for TrackedThreeFieldState {
    fn default() -> Self {
        Self {
            a: Tracked::new(0),
            b: Tracked::new(0),
            c: Tracked::new(0),
        }
    }
}

fn view_tracked_a(s: &TrackedThreeFieldState, _cx: &mut Cx<TrackedThreeFieldState>) -> El {
    plain_rows(*s.a, "a")
}

fn view_tracked_b(s: &TrackedThreeFieldState, _cx: &mut Cx<TrackedThreeFieldState>) -> El {
    plain_rows(*s.b, "b")
}

/// Browser-free `FrameHost` mirror of `platform::web::frame::WebFrameHost` driving one
/// `SharedIslandRuntime<S>` through `host_step::run`, `web_frame_gate`, `Presented::record_core`,
/// and `Presented::unchanged_core`.
struct IslandFrameHost<S: 'static> {
    island: SharedIslandRuntime<S>,
    clock: FrameClock,
    checking_gpu: bool,
    step_at: Instant,
    frames_drawn: u32,
    last_presented: Option<Presented>,
    config: wgpu::SurfaceConfiguration,
}

impl<S: 'static> IslandFrameHost<S> {
    fn new(mut island: SharedIslandRuntime<S>, start: Instant, checking_gpu: bool) -> Self {
        island.rt_mut().wall_start = Some(start);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: wgpu::TextureFormat::Bgra8Unorm,
            width: 480,
            height: 320,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: wgpu::CompositeAlphaMode::Opaque,
            view_formats: Vec::new(),
            color_space: Default::default(),
        };
        Self {
            island,
            clock: FrameClock::new(start),
            checking_gpu,
            step_at: start,
            frames_drawn: 0,
            last_presented: None,
            config,
        }
    }

    fn run_frame(&mut self, at: Instant) {
        self.step_at = at;
        let _ = host_step::run(self);
    }

    fn settle_uber_check(&mut self, at: Instant) {
        self.checking_gpu = false;
        if should_redraw_after_gpu_check(self.checking_gpu, false, self.last_presented.is_some()) {
            self.run_frame(at);
        }
    }
}

impl<S: 'static> FrameHost for IslandFrameHost<S> {
    type Drawable = ();
    type Prepared = ();

    fn gate(&mut self) -> Gate {
        let quiet_candidate = self.last_presented.is_some() && !self.checking_gpu;
        web_frame_gate(false, WebDrawKind::Gpu, quiet_candidate)
    }

    fn step_quiet(&mut self) -> StepInfo {
        self.step_runtime()
    }

    fn is_unchanged(&mut self, info: &StepInfo) -> bool {
        !self.checking_gpu
            && self.last_presented.as_ref().is_some_and(|p| {
                p.unchanged_core(self.island.rt(), &self.config, info.animating, None)
            })
    }

    fn on_unchanged(&mut self, _info: &StepInfo) {}

    fn acquire(&mut self) -> Acquire<()> {
        Acquire::Ready(())
    }

    fn step_runtime(&mut self) -> StepInfo {
        let now = self.step_at;
        let clock = &mut self.clock;
        let mut animating = false;
        let mut dt = 0.0;
        self.island.with_driver(&mut |core, app| {
            (animating, dt) = clock.advance_core(core, app, now, false);
        });
        StepInfo {
            runtime_animating: animating,
            animating,
            dt,
            update_ms: 0.0,
            presents_at: None,
        }
    }

    fn prepare_render(&mut self, _: (), _info: &mut StepInfo) -> RenderPrep<()> {
        let atlas = &mut self.island.rt_mut().text.atlas;
        atlas.dirty = None;
        for page in &mut atlas.pages {
            page.dirty = None;
        }
        RenderPrep::Ready(())
    }

    fn render(&mut self, _: &mut (), _info: &StepInfo) -> bool {
        false
    }

    fn submit_and_present(&mut self, _: (), _info: &StepInfo) -> Instant {
        self.frames_drawn += 1;
        self.step_at
    }

    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (Some(&mut self.clock), self.island.rt_mut())
    }

    fn settle(&mut self, _submitted: Instant, info: &StepInfo) {
        let rt = self.island.rt();
        let moving = info.animating || self.checking_gpu;
        if should_record_presented(true, moving, rt.stale(), rt.host.window_frame.is_some()) {
            Presented::record_core(&mut self.last_presented, rt, &self.config, false);
        } else {
            self.last_presented = None;
        }
    }
}

fn make_two_islands<S: Default + 'static>(
    mut primary_app: App<S>,
    mut second_spec: WebIsland<S>,
    start: Instant,
    second_checking_gpu: bool,
) -> (IslandFrameHost<S>, IslandFrameHost<S>, AppHandle<S>) {
    let handle = primary_app.handle();
    let primary_key = primary_app.redraw_key.take();
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = start_web_runtime(
        primary_app,
        (480.0, 320.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake.clone(),
    );
    let defaults = SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false,
        cpu_first: crate::CpuFirst::Auto,
    };
    let primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    )
    .with_redraw_key(primary_key);
    let second_key = second_spec.redraw_key.take();
    let second = primary
        .spawn_sibling(&second_spec, (480.0, 320.0), Env::new(false, 1.0), wake)
        .with_redraw_key(second_key);
    (
        IslandFrameHost::new(primary, start, false),
        IslandFrameHost::new(second, start, second_checking_gpu),
        handle,
    )
}

/// Drives one host update round (`Wake::App` + `Wake::SyncGroup`) through both islands exactly as
/// `Browser::user_event` and `IslandManager::sync_shared_group` do.
fn pump_update<S: 'static>(
    primary: &mut IslandFrameHost<S>,
    second: &mut IslandFrameHost<S>,
    at: Instant,
) {
    let (had_updates, primary_stale) = primary.island.drain_updates_checked();
    assert!(had_updates, "expected queued AppHandle::update");
    if primary_stale || primary.island.rt().stale() || primary.island.rt().needs_commit() {
        primary.run_frame(at);
    }
    if second.island.sync_from_shared() {
        second.run_frame(at);
    }
}

#[test]
fn plain_three_field_sibling_skips_unchanged_frames_once_uber_check_settles() {
    let mut now = crate::time::now();
    let step = Duration::from_millis(60);
    let app = App::new(AppSpec::new("Island", (480.0, 320.0), ThreeFieldState::default, view_plain_a))
        .canvas_id("island");
    let second_spec = WebIsland::new("second", view_plain_b).size((480.0, 320.0));
    let (mut island, mut second, handle) = make_two_islands(app, second_spec, now, true);

    // Frame 0 on both islands: `second` drew while its WebGPU `uber_check` was still pending, so
    // `last_presented` stayed `None`. Polling `uber_check` on `Wake::GpuCheck` settles it and
    // records `last_presented` on one catch-up frame (matching `Browser::on_gpu_check`).
    island.run_frame(now);
    second.run_frame(now);
    assert!(island.last_presented.is_some());
    assert!(second.last_presented.is_none(), "pending uber_check suppresses last_presented");

    now += Duration::from_millis(16);
    second.settle_uber_check(now);
    assert!(second.last_presented.is_some(), "settled uber_check must record last_presented on sibling");

    // 20 changes to `c` (shown by neither): 0 draws on BOTH islands.
    let (a0, b0) = (island.frames_drawn, second.frames_drawn);
    for _ in 0..20 {
        now += step;
        handle.update(|s, _| s.c += 1);
        pump_update(&mut island, &mut second, now);
    }
    assert_eq!(island.frames_drawn - a0, 0, "20 changes to c must draw 0 frames on primary");
    assert_eq!(second.frames_drawn - b0, 0, "20 changes to c must draw 0 frames on sibling");

    // 20 changes to `a` (shown only by `island`): 20 draws on `island`, 0 draws on `second`.
    let (a0, b0) = (island.frames_drawn, second.frames_drawn);
    for _ in 0..20 {
        now += step;
        handle.update(|s, _| s.a += 1);
        pump_update(&mut island, &mut second, now);
    }
    assert_eq!(island.frames_drawn - a0, 20, "20 changes to a must draw 20 frames on primary");
    assert_eq!(second.frames_drawn - b0, 0, "20 changes to a must draw 0 frames on sibling");

    // 20 changes to `b` (shown only by `second`): 0 draws on `island`, 20 draws on `second`.
    let (a0, b0) = (island.frames_drawn, second.frames_drawn);
    for _ in 0..20 {
        now += step;
        handle.update(|s, _| s.b += 1);
        pump_update(&mut island, &mut second, now);
    }
    assert_eq!(island.frames_drawn - a0, 0, "20 changes to b must draw 0 frames on primary");
    assert_eq!(second.frames_drawn - b0, 20, "20 changes to b must draw 20 frames on sibling");
}

#[test]
fn redraw_when_selector_skips_view_commits_and_draws_for_unrelated_fields() {
    let mut now = crate::time::now();
    let step = Duration::from_millis(60);
    let app = App::new(AppSpec::new("Island", (480.0, 320.0), ThreeFieldState::default, view_plain_a))
        .canvas_id("island")
        .redraw_when(|s| s.a);
    let second_spec = WebIsland::new("second", view_plain_b)
        .size((480.0, 320.0))
        .redraw_when(|s| s.b);
    let (mut island, mut second, handle) = make_two_islands(app, second_spec, now, false);

    // Initial frames commit and latch each island's redraw key.
    island.run_frame(now);
    second.run_frame(now);

    // 20 changes to `c`: 0 commits AND 0 draws on BOTH islands.
    let (a_draws, b_draws) = (island.frames_drawn, second.frames_drawn);
    let (a_commits, b_commits) = (island.island.rt().stats.commits, second.island.rt().stats.commits);
    for _ in 0..20 {
        now += step;
        handle.update(|s, _| s.c += 1);
        pump_update(&mut island, &mut second, now);
    }
    assert_eq!(island.frames_drawn - a_draws, 0);
    assert_eq!(second.frames_drawn - b_draws, 0);
    assert_eq!(island.island.rt().stats.commits - a_commits, 0, "primary redraw_when must skip view/commit on c");
    assert_eq!(second.island.rt().stats.commits - b_commits, 0, "sibling redraw_when must skip view/commit on c");

    // 20 changes to `a`: 20 commits & draws on `island`, 0 commits & 0 draws on `second`.
    let (a_draws, b_draws) = (island.frames_drawn, second.frames_drawn);
    let (a_commits, b_commits) = (island.island.rt().stats.commits, second.island.rt().stats.commits);
    for _ in 0..20 {
        now += step;
        handle.update(|s, _| s.a += 1);
        pump_update(&mut island, &mut second, now);
    }
    assert_eq!(island.frames_drawn - a_draws, 20);
    assert_eq!(second.frames_drawn - b_draws, 0);
    assert_eq!(island.island.rt().stats.commits - a_commits, 20);
    assert_eq!(second.island.rt().stats.commits - b_commits, 0, "sibling redraw_when must skip view/commit on a");

    // 20 changes to `b`: 0 commits & 0 draws on `island`, 20 commits & draws on `second`.
    let (a_draws, b_draws) = (island.frames_drawn, second.frames_drawn);
    let (a_commits, b_commits) = (island.island.rt().stats.commits, second.island.rt().stats.commits);
    for _ in 0..20 {
        now += step;
        handle.update(|s, _| s.b += 1);
        pump_update(&mut island, &mut second, now);
    }
    assert_eq!(island.frames_drawn - a_draws, 0);
    assert_eq!(second.frames_drawn - b_draws, 20);
    assert_eq!(island.island.rt().stats.commits - a_commits, 0, "primary redraw_when must skip view/commit on b");
    assert_eq!(second.island.rt().stats.commits - b_commits, 20);
}

#[test]
fn tracked_three_field_islands_with_redraw_when_skip_unrelated_commits_and_draws() {
    let mut now = crate::time::now();
    let step = Duration::from_millis(60);
    let app = App::new(AppSpec::new(
        "TrackedIsland",
        (480.0, 320.0),
        TrackedThreeFieldState::default,
        view_tracked_a,
    ))
    .canvas_id("island")
    .redraw_when(|s| Tracked::version(&s.a));
    let second_spec = WebIsland::new("second", view_tracked_b)
        .size((480.0, 320.0))
        .redraw_when(|s| Tracked::version(&s.b));
    let (mut island, mut second, handle) = make_two_islands(app, second_spec, now, false);

    island.run_frame(now);
    second.run_frame(now);

    let (a_draws, b_draws) = (island.frames_drawn, second.frames_drawn);
    let (a_commits, b_commits) = (island.island.rt().stats.commits, second.island.rt().stats.commits);
    for _ in 0..20 {
        now += step;
        handle.update(|s, _| *s.c += 1);
        pump_update(&mut island, &mut second, now);
    }
    assert_eq!(island.frames_drawn - a_draws, 0);
    assert_eq!(second.frames_drawn - b_draws, 0);
    assert_eq!(island.island.rt().stats.commits - a_commits, 0);
    assert_eq!(second.island.rt().stats.commits - b_commits, 0);

    let (a_draws, b_draws) = (island.frames_drawn, second.frames_drawn);
    for _ in 0..20 {
        now += step;
        handle.update(|s, _| *s.a += 1);
        pump_update(&mut island, &mut second, now);
    }
    assert_eq!(island.frames_drawn - a_draws, 20);
    assert_eq!(second.frames_drawn - b_draws, 0);

    let (a_draws, b_draws) = (island.frames_drawn, second.frames_drawn);
    for _ in 0..20 {
        now += step;
        handle.update(|s, _| *s.b += 1);
        pump_update(&mut island, &mut second, now);
    }
    assert_eq!(island.frames_drawn - a_draws, 0);
    assert_eq!(second.frames_drawn - b_draws, 20);
}

#[test]
fn redraw_when_preserves_initial_frame_tx_side_effects_local_only_and_sibling_clicks() {
    fn click_view(s: &ThreeFieldState, _cx: &mut Cx<ThreeFieldState>) -> El {
        col()
            .w(200.0)
            .h(120.0)
            .child(
                el().key("bump-b")
                    .w(100.0)
                    .h(40.0)
                    .on_press(|s: &mut ThreeFieldState| s.b += 1)
                    .child(text(format!("b={}", s.b))),
            )
            .child(
                el().key("bump-a")
                    .w(100.0)
                    .h(40.0)
                    .on_press(|s: &mut ThreeFieldState| s.a += 1)
                    .child(text(format!("a={}", s.a))),
            )
    }

    let mut now = crate::time::now();
    let app = App::new(AppSpec::new("Island", (480.0, 320.0), ThreeFieldState::default, view_plain_a))
        .canvas_id("island")
        .redraw_when(|s| s.a);
    let second_spec = WebIsland::new("second", click_view)
        .size((200.0, 120.0))
        .redraw_when(|s| s.b);
    let (mut island, mut second, handle) = make_two_islands(app, second_spec, now, false);

    // 1. Pre-Frame-0 mutation must NEVER be suppressed before the first commit latches the key.
    handle.update(|s, _| s.c += 1);
    let (had, stale) = island.island.drain_updates_checked();
    assert!(had && stale, "pre-commit update must not be suppressed");
    assert!(second.island.sync_from_shared(), "pre-commit sibling sync must not be suppressed");

    island.run_frame(now);
    second.run_frame(now);

    // 2. Sibling click mutating `b` skips primary (`sync_from_shared == false`); clicking `a`
    // wakes primary (`sync_from_shared == true`).
    now += Duration::from_millis(16);
    second.island.with_driver(&mut |core, app| {
        core.pointer_move(app, 20.0, 20.0);
        core.pointer_down(app, 20.0, 20.0);
        core.pointer_up(app, 20.0, 20.0);
        core.frame(app, 0.016);
    });
    assert_eq!(island.island.state.borrow().b, 1);
    assert!(!island.island.sync_from_shared(), "primary redraw_when must skip sibling mutation to b");

    now += Duration::from_millis(16);
    second.island.with_driver(&mut |core, app| {
        core.pointer_move(app, 20.0, 60.0);
        core.pointer_down(app, 20.0, 60.0);
        core.pointer_up(app, 20.0, 60.0);
        core.frame(app, 0.016);
    });
    assert_eq!(island.island.state.borrow().a, 1);
    assert!(island.island.sync_from_shared(), "primary redraw_when must wake on sibling mutation to a");
    island.run_frame(now);

    // 3. `AppHandle::update` with `Tx::local_only()` is not suppressed on primary and does not
    // wake sibling.
    handle.update(|s, tx: &mut Tx| {
        s.c += 1;
        tx.local_only();
    });
    let (had, stale) = island.island.drain_updates_checked();
    assert!(had && stale, "local_only update must still mark primary stale");
    assert!(!second.island.sync_from_shared(), "local_only update must not wake sibling");
    now += Duration::from_millis(16);
    island.run_frame(now);

    // 4. `AppHandle::update` mutating unrelated `c` while calling `tx.quit()` still latches the
    // shell request even though primary's redraw key did not change.
    handle.update(|s, tx: &mut Tx| {
        s.c += 1;
        tx.quit();
    });
    let (had, stale) = island.island.drain_updates_checked();
    assert!(had && !stale, "unrelated state change with tx.quit keeps primary view clean");
    assert!(island.island.rt().shell_request.is_some(), "tx.quit must still latch on primary");
    assert!(!second.island.sync_from_shared(), "sibling redraw_when still skips unrelated c");
}