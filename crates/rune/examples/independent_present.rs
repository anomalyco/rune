//! Live Phase 1b independent presentation example rendering real opt-in retained 2D layers inside
//! a Rune window (`El::retained_layer`), with:
//! - Two crossing spring-animated retained cards (front card uses isolated group opacity `0.75`).
//! - A scrollable retained card stack clamped strictly to its contiguous `PopulatedRange`.
//! - A toggleable popover overlay painted ABOVE the retained layers proving z-order hit blocking.
//! - A "Stall 50 ms" button that flips motion and defers a 50 ms UI sleep by 95 ms via
//!   `Tx::wake_at_key` + `AppSpec::poll` so the stall fires after retained motion has started.
//! - Optional `--summary` CLI flag running the deterministic inline + native 50 ms stall readout.
//! - Optional `--stall-check` native CLI flag running 3 ABBA blocks (12 trials) and reporting
//!   worker samples, host `Drawn`/`Skipped`/`Unchanged` attempts, and `on_frame_presented` gaps.
//!
//! Run live window:
//! `cargo run -p rune --example independent_present`
//!
//! Run headless summary:
//! `cargo run -p rune --example independent_present -- --summary`
//!
//! Run native ABBA stall check:
//! `cargo run -p rune --example independent_present -- --stall-check`

#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use rune::present::{
    DeviceGeneration, HitRegion, InlinePresenter, PopulatedRange, PresentRect, PresenterConfig,
    PropertyUpdate, ResourceFence, RetainedLayerDesc, RetainedLayerId, RetainedLayerSpec,
    SceneGeneration, ScenePatch, SceneSnapshot, ScrollConfig, SurfaceGeneration, TargetGeneration,
    TargetId,
};
use rune::{
    App, AppSpec, Color, Cx, El, IntoPressHandler, Spring, Tx, Vec2, WakeKey, col, el, row, text,
};

const STALL_DELAY_S: f64 = 0.095;
const STALL_WAKE_KEY: WakeKey = WakeKey::new(1);
#[cfg(not(target_arch = "wasm32"))]
const STALL_DURATION: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum PendingStall {
    #[default]
    Idle,
    Armed { due_s: f64 },
}

const BG: Color = Color { r: 0.04, g: 0.05, b: 0.07, a: 1.0 };
const SURFACE: Color = Color { r: 0.09, g: 0.11, b: 0.15, a: 1.0 };
const BORDER: Color = Color { r: 0.22, g: 0.26, b: 0.34, a: 1.0 };
const INK: Color = Color { r: 0.92, g: 0.94, b: 0.98, a: 1.0 };
const MUTED: Color = Color { r: 0.62, g: 0.67, b: 0.76, a: 1.0 };
const CARD_BACK: Color = Color { r: 0.17, g: 0.45, b: 0.88, a: 1.0 };
const CARD_FRONT: Color = Color { r: 0.84, g: 0.29, b: 0.36, a: 1.0 };
const INNER_BADGE: Color = Color { r: 0.96, g: 0.76, b: 0.26, a: 1.0 };
const POPOVER_BG: Color = Color { r: 0.14, g: 0.17, b: 0.23, a: 0.96 };
const BTN_BG: Color = Color { r: 0.16, g: 0.20, b: 0.28, a: 1.0 };
const ROW_A: Color = Color { r: 0.11, g: 0.14, b: 0.20, a: 1.0 };
const ROW_B: Color = Color { r: 0.13, g: 0.17, b: 0.24, a: 1.0 };

struct DemoState {
    swapped: bool,
    faded: bool,
    threaded: bool,
    show_popover: bool,
    fallback_blur: bool,
    impulse_seq: u64,
    impulse_vel: Vec2,
    back_hits: u32,
    front_hits: u32,
    popover_hits: u32,
    stage_hits: u32,
    stalls_run: u32,
    pending_stall: PendingStall,
}

impl Default for DemoState {
    fn default() -> Self {
        Self {
            swapped: false,
            faded: true,
            threaded: true,
            show_popover: false,
            fallback_blur: false,
            impulse_seq: 0,
            impulse_vel: Vec2::ZERO,
            back_hits: 0,
            front_hits: 0,
            popover_hits: 0,
            stage_hits: 0,
            stalls_run: 0,
            pending_stall: PendingStall::Idle,
        }
    }
}

fn button<M>(key: &str, label: &str, on_click: impl IntoPressHandler<M>) -> El {
    el().key(key)
        .padding(8.0)
        .radius(6.0)
        .fill(BTN_BG)
        .border(1.0, BORDER)
        .on_press(on_click)
        .child(text(label).color(INK))
}

fn view(s: &DemoState, _: &mut Cx<DemoState>) -> El {
    let spring = Spring::new(0.45, 0.08);
    let back_tx = if s.swapped { Vec2::new(360.0, 0.0) } else { Vec2::ZERO };
    let front_tx = if s.swapped { Vec2::new(-360.0, 0.0) } else { Vec2::ZERO };
    let front_opacity = if s.faded { 0.72 } else { 1.0 };

    let back_spec = RetainedLayerSpec::new(RetainedLayerId(1))
        .with_translation_spring(back_tx, spring)
        .with_resource_fence(ResourceFence(1))
        .with_threaded(s.threaded);

    let front_spec = RetainedLayerSpec::new(RetainedLayerId(2))
        .with_translation_spring(front_tx, spring)
        .with_opacity_spring(front_opacity, Spring::new(0.3, 0.0))
        .with_resource_fence(ResourceFence(2))
        .with_threaded(s.threaded);

    let populated = PopulatedRange::vertical(0.0, 960.0);
    let mut list_spec = RetainedLayerSpec::new(RetainedLayerId(3))
        .with_scroll(ScrollConfig::vertical(populated, 0.0))
        .with_threaded(s.threaded);
    if s.impulse_seq > 0 {
        list_spec = list_spec.with_scroll_impulse(s.impulse_seq, s.impulse_vel);
    }

    let mut front_card = el()
        .key("card_front")
        .absolute(390.0, 24.0)
        .size(190.0, 96.0)
        .padding(12.0)
        .radius(10.0)
        .fill(CARD_FRONT)
        .border(1.0, INK)
        .on_press(|s: &mut DemoState| s.front_hits += 1)
        .child(
            col()
                .gap(6.0)
                .child(text(format!("Front Retained ({})", s.front_hits)).color(INK))
                .child(
                    el().key("badge")
                        .size(130.0, 28.0)
                        .padding(4.0)
                        .radius(4.0)
                        .fill(INNER_BADGE)
                        .child(text("Isolated Opacity").color(BG)),
                ),
        );
    if s.fallback_blur {
        front_card = front_card.backdrop_blur(8.0);
    }

    let mut stage = el()
        .key("stage")
        .size(620.0, 148.0)
        .radius(10.0)
        .fill(SURFACE)
        .border(1.0, BORDER)
        .on_press(|s: &mut DemoState| s.stage_hits += 1)
        .child(
            el().key("card_back")
                .absolute(30.0, 24.0)
                .size(190.0, 96.0)
                .padding(12.0)
                .radius(10.0)
                .fill(CARD_BACK)
                .border(1.0, BORDER)
                .on_press(|s: &mut DemoState| s.back_hits += 1)
                .child(
                    col()
                        .gap(6.0)
                        .child(text(format!("Back Retained ({})", s.back_hits)).color(INK))
                        .child(text("Click while crossing").color(INK)),
                )
                .retained_layer(back_spec),
        )
        .child(front_card.retained_layer(front_spec));

    if s.show_popover {
        stage = stage.child(
            el().key("popover_overlay")
                .absolute(180.0, 14.0)
                .size(260.0, 120.0)
                .padding(14.0)
                .radius(10.0)
                .fill(POPOVER_BG)
                .border(1.0, INNER_BADGE)
                .raise()
                .on_press(|s: &mut DemoState| s.popover_hits += 1)
                .child(
                    col()
                        .gap(6.0)
                        .child(text(format!("Popover Occluder ({})", s.popover_hits)).color(INK))
                        .child(
                            text("Painted above retained layers; blocks hits underneath.")
                                .color(MUTED),
                        ),
                ),
        );
    }

    let list_rows = (0..18).map(|idx| {
        el().key(format!("row_{idx}"))
            .size(596.0, 46.0)
            .padding(10.0)
            .radius(6.0)
            .fill(if idx % 2 == 0 { ROW_A } else { ROW_B })
            .child(
                text(format!(
                    "Retained row #{idx:02} — clamped inside PopulatedRange [0, 960]"
                ))
                .color(INK),
            )
    });

    col()
        .w_full()
        .h_full()
        .padding(20.0)
        .gap(14.0)
        .fill(BG)
        .child(text("Independent Presentation — Live Retained Layers").color(INK))
        .child(
            row()
                .gap(8.0)
                .child(button("btn_swap", "Swap Cards", |s: &mut DemoState| {
                    s.swapped = !s.swapped;
                }))
                .child(button(
                    "btn_fade",
                    if s.faded { "Opacity: 0.72" } else { "Opacity: 1.00" },
                    |s: &mut DemoState| s.faded = !s.faded,
                ))
                .child(button(
                    "btn_pop",
                    if s.show_popover { "Hide Popover" } else { "Show Popover" },
                    |s: &mut DemoState| s.show_popover = !s.show_popover,
                ))
                .child(button(
                    "btn_mode",
                    if s.threaded { "Exec: Threaded" } else { "Exec: Inline" },
                    |s: &mut DemoState| s.threaded = !s.threaded,
                ))
                .child(button(
                    "btn_blur",
                    if s.fallback_blur { "Fallback: Blur" } else { "Eligible 2D" },
                    |s: &mut DemoState| s.fallback_blur = !s.fallback_blur,
                ))
                .child(button(
                    "btn_stall",
                    "Stall 50ms",
                    |s: &mut DemoState, tx: &mut Tx| {
                        s.swapped = !s.swapped;
                        s.stalls_run += 1;
                        let due_s = tx.clock() + STALL_DELAY_S;
                        s.pending_stall = PendingStall::Armed { due_s };
                        tx.wake_at_key(STALL_WAKE_KEY, due_s);
                    },
                )),
        )
        .child(
            text(format!(
                "Hits — back: {}  front: {}  popover: {}  stage: {}  stalls: {}",
                s.back_hits, s.front_hits, s.popover_hits, s.stage_hits, s.stalls_run
            ))
            .color(MUTED),
        )
        .child(stage)
        .child(
            row()
                .gap(8.0)
                .child(button("btn_fling_down", "Fling List Down", |s: &mut DemoState| {
                    s.impulse_seq += 1;
                    s.impulse_vel = Vec2::new(0.0, 1800.0);
                }))
                .child(button("btn_fling_up", "Fling List Up", |s: &mut DemoState| {
                    s.impulse_seq += 1;
                    s.impulse_vel = Vec2::new(0.0, -1800.0);
                })),
        )
        .child(
            el().key("scroll_stage")
                .size(620.0, 260.0)
                .padding(12.0)
                .radius(10.0)
                .fill(SURFACE)
                .border(1.0, BORDER)
                .child(
                    col()
                        .key("retained_list")
                        .size(596.0, 236.0)
                        .gap(6.0)
                        .children(list_rows)
                        .retained_layer(list_spec),
                ),
        )
}

fn build_initial_snapshot(viewport: PresentRect, dpi_scale: f32) -> SceneSnapshot {
    let card_back = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(40.0, 40.0, 120.0, 72.0),
        viewport,
    )
    .with_hit_region(HitRegion::new(
        TargetId(101),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 120.0, 72.0),
    ))
    .with_content_id(1001)
    .with_resource_fence(ResourceFence(1));

    let card_front = RetainedLayerDesc::new(
        RetainedLayerId(2),
        TargetGeneration(1),
        PresentRect::new(360.0, 40.0, 120.0, 72.0),
        viewport,
    )
    .with_opacity(0.75)
    .with_hit_region(HitRegion::new(
        TargetId(202),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 120.0, 72.0),
    ))
    .with_resource_fence(ResourceFence(2));

    let populated = PopulatedRange::vertical(1000.0, 2600.0);
    let scroll_list = RetainedLayerDesc::new(
        RetainedLayerId(3),
        TargetGeneration(1),
        PresentRect::new(40.0, 150.0, 560.0, 400.0),
        viewport,
    )
    .with_scroll(ScrollConfig::vertical(populated, 1400.0))
    .with_hit_region(HitRegion::new(
        TargetId(303),
        TargetGeneration(1),
        PresentRect::new(0.0, 1450.0, 560.0, 44.0),
    ));

    SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        viewport,
        dpi_scale,
        vec![card_back, card_front, scroll_list],
    )
}

fn build_motion_patch() -> ScenePatch {
    let spring = Spring::new(0.35, 0.0);
    ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(1),
        target: Vec2::new(320.0, 0.0),
        spring: Some(spring),
    })
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(2),
        target: Vec2::new(-320.0, 0.0),
        spring: Some(spring),
    })
    .with_property(PropertyUpdate::ScrollImpulse {
        id: RetainedLayerId(3),
        velocity: Vec2::new(0.0, -12_000.0),
        decay: None,
    })
}

fn run_summary() {
    let viewport = PresentRect::new(0.0, 0.0, 640.0, 600.0);
    let dpi_scale = 2.0;
    let cfg = PresenterConfig::default().with_refresh_hz(120.0);
    let mut inline = InlinePresenter::with_cpu_timing(cfg, viewport, dpi_scale);
    let _ = inline.apply_snapshot(build_initial_snapshot(viewport, dpi_scale), 0.0);
    if let Err(err) = inline.apply_patch(build_motion_patch(), 0.0) {
        eprintln!("inline patch failed: {err:?}");
        return;
    }
    let stall_frames = inline.advance_to(0.050);
    let last_scroll_y = stall_frames
        .last()
        .and_then(|f| f.layer(RetainedLayerId(3)))
        .map_or(0.0, |l| l.scroll_offset.y);
    println!(
        "inline fallback: {} frames across 50ms window, clamped scroll_y={:.1} (>= 1000.0)",
        stall_frames.len(),
        last_scroll_y,
    );

    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};

        use rune::present::{ThreadedPacing, ThreadedPresenter};

        let epoch = rune::time::now();
        let emitted = Arc::new(AtomicU64::new(0));
        let emitted_w = Arc::clone(&emitted);
        if let Ok(mut presenter) = ThreadedPresenter::spawn_with(
            cfg.with_history_capacity(32),
            viewport,
            dpi_scale,
            ThreadedPacing::DisplayClock { epoch },
            Some(Box::new(move |_| {
                emitted_w.fetch_add(1, Ordering::Relaxed);
            })),
        ) {
            let t0 = presenter.now_s();
            if let Err(err) =
                presenter.submit_snapshot(build_initial_snapshot(viewport, dpi_scale), t0)
            {
                eprintln!("threaded snapshot failed: {err:?}");
            }
            if let Err(err) = presenter.submit_patch(build_motion_patch(), presenter.now_s()) {
                eprintln!("threaded patch failed: {err:?}");
            }
            let _ = presenter.sync();
            let before = emitted.load(Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(50));
            let after = emitted.load(Ordering::Relaxed);
            let stats = presenter.stats();
            println!(
                "threaded 120Hz @ {}x{} ({}x DPI): {} frames emitted during 50ms stall (total={}, missed={}, discarded={}, scroll_clamps={})",
                viewport.w,
                viewport.h,
                dpi_scale,
                after.saturating_sub(before),
                stats.submitted_frames,
                stats.missed_deadlines,
                stats.discarded_frames,
                stats.scroll_clamps,
            );
            presenter.shutdown();
        }
    }
}

fn poll(s: &mut DemoState, now_s: f64, _tx: &mut Tx) -> bool {
    if let PendingStall::Armed { due_s } = s.pending_stall
        && now_s >= due_s
    {
        s.pending_stall = PendingStall::Idle;
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::sleep(STALL_DURATION);
    }
    false
}

fn app_spec() -> AppSpec<DemoState> {
    AppSpec {
        poll: Some(poll),
        ..AppSpec::new("Independent Presentation (Retained Layers)", (680.0, 590.0), DemoState::default, view)
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod stall_check {
    use std::collections::{HashMap, HashSet};
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
    use std::time::Duration;

    use rune::present::{
        ArmSummary, EncodedAttempt, FeedbackAvailability, FrameId, PresentFeedback,
        RetainedLayerId, StallTrialWindow, WorkerSample, analyze_stall_trial, summarize_arm,
    };
    use rune::time::Instant;
    use rune::{App, AppHandle, FrameOutcome, Runtime};

    use super::{DemoState, STALL_DURATION, app_spec};

    const ABBA_BLOCK: [bool; 4] = [false, true, true, false];
    const ABBA_BLOCKS: usize = 3;
    const EXPECTED_TRIALS: usize = ABBA_BLOCKS * ABBA_BLOCK.len();
    const EXPECTED_PER_ARM: usize = EXPECTED_TRIALS / 2;
    const TRACKED_LAYER: RetainedLayerId = RetainedLayerId(1);
    fn ms(n: u64) -> Duration { Duration::from_millis(n) }

    struct Trial {
        block_ui: bool,
        start: Instant,
        end: Instant,
        actual_cb: Duration,
        window_s: Option<(f64, f64)>,
        ev_before: u64,
        ev_after: Option<u64>,
        missed_before: u64,
        missed_after: Option<u64>,
        moved: bool,
    }

    #[derive(Default)]
    struct Recorder {
        ready: bool,
        threaded: bool,
        refresh_hz: Option<f64>,
        drawn_total: u64,
        pending: HashSet<u64>,
        last_fid: u64,
        last_submitted: u64,
        last_raw_evictions: u64,
        ring_evictions: u64,
        missed_worker_samples: u64,
        samples: Vec<WorkerSample>,
        attempts: Vec<EncodedAttempt>,
        feedback: HashMap<u64, PresentFeedback>,
        any_fb: bool,
        back_x: Option<f32>,
        flip_x: Option<f32>,
        moved: bool,
        trials: Vec<Trial>,
    }

    impl Recorder {
        fn harvest(&mut self, rt: &Runtime<DemoState>) {
            self.threaded |= rt.present_is_threaded();
            if let Some((rect, _)) = rt.presented("card_back") {
                self.back_x = Some(rect[0]);
                if let Some(x0) = self.flip_x && (rect[0] - x0).abs() > 0.01 { self.moved = true; }
            }
            let stats = rt.present_stats();
            let stats_submitted = stats.as_ref().map(|st| st.submitted_frames);
            if let Some(raw_ev) = stats.as_ref().map(|st| st.history_evictions) {
                let delta = if raw_ev >= self.last_raw_evictions { raw_ev - self.last_raw_evictions } else { raw_ev };
                self.ring_evictions = self.ring_evictions.saturating_add(delta);
                self.last_raw_evictions = raw_ev;
            }
            let latest = rt.present_latest_frame();
            if let Some(sub) = stats_submitted && sub < self.last_submitted {
                self.last_submitted = 0;
                self.last_fid = 0;
            }
            let (mut harvested, mut missing_ids) = (0u64, 0u64);
            let has_latest = latest.is_some();
            if let Some(latest) = latest {
                let top = latest.frame_id.0;
                if top < self.last_fid { self.last_fid = 0; self.last_submitted = 0; }
                if top > self.last_fid {
                    for raw in (self.last_fid + 1)..=top {
                        let frame = if raw == top { Some(Arc::clone(&latest)) } else { rt.present_frame(FrameId(raw)) };
                        if let Some(f) = frame {
                            harvested = harvested.saturating_add(1);
                            if let Some(l) = f.layer(TRACKED_LAYER) {
                                let x = if l.translation.x == 0.0 { 0.0 } else { l.translation.x };
                                self.samples.push(WorkerSample { frame_id: f.frame_id, sample_time_s: f.timing.sample_time_s, translation_x_bits: x.to_bits() });
                            }
                        } else {
                            missing_ids = missing_ids.saturating_add(1);
                        }
                    }
                    self.last_fid = top;
                }
            }
            let submitted_delta = stats_submitted.map_or(0, |sub| sub.saturating_sub(self.last_submitted));
            let missed_now = missing_ids.max(submitted_delta.saturating_sub(harvested));
            self.missed_worker_samples = self.missed_worker_samples.saturating_add(missed_now);
            if !has_latest && missed_now > 0 { self.last_fid = self.last_fid.saturating_add(missed_now); }
            let advanced = self.last_submitted.saturating_add(harvested).saturating_add(missed_now);
            self.last_submitted = stats_submitted.map_or(advanced, |sub| advanced.max(sub));

            let now = rune::time::now();
            for t in &mut self.trials {
                if now >= t.end {
                    if t.window_s.is_none() && let (Some(a), Some(b)) = (rt.present_secs_for_instant(t.start), rt.present_secs_for_instant(t.end)) {
                        t.window_s = Some((a, b));
                    }
                    if t.ev_after.is_none() && t.window_s.is_some() {
                        t.ev_after = Some(self.ring_evictions);
                        t.missed_after = Some(self.missed_worker_samples);
                    }
                }
            }
        }
    }

    fn lock(rec: &Mutex<Recorder>) -> MutexGuard<'_, Recorder> { rec.lock().unwrap_or_else(PoisonError::into_inner) }

    fn recv_wait<T>(rx: &mpsc::Receiver<T>, exited: &AtomicBool) -> Option<T> {
        let deadline = rune::time::now() + ms(5_000);
        while !exited.load(Ordering::Acquire) {
            let wait = deadline.saturating_duration_since(rune::time::now()).min(ms(25));
            match rx.recv_timeout(wait) {
                Ok(v) => return Some(v),
                Err(mpsc::RecvTimeoutError::Timeout) if rune::time::now() < deadline => {}
                Err(_) => return None,
            }
        }
        None
    }

    fn wait_ready(h: &AppHandle<DemoState>, rec: &Mutex<Recorder>, cv: &Condvar, exited: &AtomicBool) -> bool {
        let deadline = rune::time::now() + ms(5_000);
        while !exited.load(Ordering::Acquire) && h.window_error().is_none() {
            let guard = lock(rec);
            if guard.ready { return true; }
            let now = rune::time::now();
            if now >= deadline {
                drop(guard);
                eprintln!("stall-check: timed out waiting for on_ready");
                return false;
            }
            let wait = deadline.saturating_duration_since(now).min(ms(25));
            drop(cv.wait_timeout(guard, wait).unwrap_or_else(PoisonError::into_inner));
        }
        false
    }

    fn drive(h: AppHandle<DemoState>, rec: Arc<Mutex<Recorder>>, cv: Arc<Condvar>, exited: Arc<AtomicBool>) {
        if !wait_ready(&h, &rec, &cv, &exited) {
            h.quit();
            return;
        }
        std::thread::sleep(ms(1_800));
        for block_ui in ABBA_BLOCK.into_iter().cycle().take(EXPECTED_TRIALS) {
            let (tx, rx) = mpsc::channel();
            let rf = Arc::clone(&rec);
            h.update(move |s, _| {
                s.swapped = !s.swapped;
                {
                    let mut g = lock(&rf);
                    g.flip_x = g.back_x;
                    g.moved = false;
                }
                tx.send(()).ok();
            });
            if recv_wait(&rx, &exited).is_none() { h.quit(); return; }
            std::thread::sleep(ms(95));
            let (tx, rx) = mpsc::channel();
            let rt = Arc::clone(&rec);
            h.update_if(move |_, _| {
                let start = rune::time::now();
                let (ev_before, missed_before, moved) = { let g = lock(&rt); (g.ring_evictions, g.missed_worker_samples, g.moved) };
                if block_ui { std::thread::sleep(STALL_DURATION); }
                let cb = rune::time::now().saturating_duration_since(start);
                tx.send((start, cb, ev_before, missed_before, moved)).ok();
                false
            });
            let Some((start, actual_cb, ev_before, missed_before, moved)) = recv_wait(&rx, &exited) else { h.quit(); return; };
            if !block_ui { std::thread::sleep(STALL_DURATION); }
            lock(&rec).trials.push(Trial {
                block_ui, start, end: start + STALL_DURATION, actual_cb,
                window_s: None, ev_before, ev_after: None, missed_before, missed_after: None, moved,
            });
            std::thread::sleep(ms(850));
        }
        h.wake();
        let drain_end = rune::time::now() + ms(400);
        while rune::time::now() < drain_end && !exited.load(Ordering::Acquire) {
            let done = {
                let g = lock(&rec);
                g.any_fb && g.pending.is_empty()
            };
            if done { break; }
            std::thread::sleep(ms(10));
            h.wake();
        }
        h.quit();
    }

    fn fmt_ms(v: Option<f64>) -> String { v.map_or_else(|| "n/a".to_owned(), |x| format!("{x:.2}ms")) }
    fn fmt_rng(v: Option<(f64, f64)>) -> String { v.map_or_else(|| "n/a".to_owned(), |(a, b)| format!("[{a:.2}..{b:.2}]ms")) }

    fn print_arm(label: &str, a: &ArmSummary, moved: usize, missed: u64) {
        let dr = a.drawn_range.map_or_else(|| "n/a".to_owned(), |(lo, hi)| format!("[{lo}..{hi}]"));
        let resolved_s1 = a.resolved_stage1_trials();
        let s1 = if resolved_s1 == 0 {
            format!("n/a (unresolved={}/{})", a.unresolved_stage1, a.trials)
        } else if a.unresolved_stage1 > 0 {
            format!("w={} x={} ev={} missed_worker_samples={missed} ({}/{} resolved, {} unresolved)", a.total_worker_samples, a.total_worker_distinct_x, a.total_worker_evictions, resolved_s1, a.trials, a.unresolved_stage1)
        } else {
            format!("w={} x={} ev={} missed_worker_samples={missed}", a.total_worker_samples, a.total_worker_distinct_x, a.total_worker_evictions)
        };
        println!(
            "{label}: trials={} moved={moved}/{} cb={} {} | s1 {s1} | s2 d={} {dr}/trial u={} sk={}(t={},c={},s={},o={})",
            a.trials, a.trials, fmt_ms(a.actual_callback_ms_median), fmt_rng(a.actual_callback_ms_range),
            a.total_drawn, a.total_unchanged, a.total_skipped(),
            a.total_skipped_timeout, a.total_skipped_covered, a.total_skipped_surface, a.total_skipped_other,
        );
        if a.feedback_availability == FeedbackAvailability::Unavailable {
            println!("  s3 presented: n/a");
        } else {
            println!(
                "  s3 presented: pre={} post={} none={} unrep={} gap={} {} clean={} {} ({}/{}) fresh={} {}",
                a.total_pre_entry_positive_presents, a.total_post_entry_positive_presents,
                a.total_drawn_none_reported, a.total_drawn_unreported,
                fmt_ms(a.largest_gap_ms_median), fmt_rng(a.largest_gap_ms_range),
                fmt_ms(a.clean_gap_ms_median), fmt_rng(a.clean_gap_ms_range),
                a.clean_gap_trials, a.trials,
                fmt_ms(a.first_fresh_present_ms_median), fmt_rng(a.first_fresh_present_ms_range),
            );
        }
    }

    pub fn run() -> ExitCode {
        rune::orderly_exit();
        let rec = Arc::new(Mutex::new(Recorder::default()));
        let cv = Arc::new(Condvar::new());
        let exited = Arc::new(AtomicBool::new(false));
        let (r0, cv0, r1, r2, r3) = (Arc::clone(&rec), Arc::clone(&cv), Arc::clone(&rec), Arc::clone(&rec), Arc::clone(&rec));
        let app = App::new(app_spec())
            .on_ready(move |_| {
                lock(&r0).ready = true;
                cv0.notify_all();
            })
            .on_frame_encoded(move |f| {
                let mut g = lock(&r1);
                if g.refresh_hz.is_none() { g.refresh_hz = f.refresh_hz(); }
                if f.outcome() == FrameOutcome::Drawn {
                    g.drawn_total = g.drawn_total.saturating_add(1);
                    if !g.feedback.contains_key(&f.seq()) { g.pending.insert(f.seq()); }
                }
                g.attempts.push(EncodedAttempt { seq: f.seq(), at: f.at(), outcome: f.outcome(), skipped: f.skipped() });
            })
            .on_frame_presented(move |p| {
                let fb = p.presented_at().map_or(PresentFeedback::NoneReported, PresentFeedback::Positive);
                let mut g = lock(&r2);
                g.any_fb = true;
                g.pending.remove(&p.seq());
                g.feedback.insert(p.seq(), fb);
            })
            .on_frame_drawn(move |rt| lock(&r3).harvest(rt));
        let handle = app.handle();
        let (hh, rh, cvh, exh) = (handle.clone(), Arc::clone(&rec), Arc::clone(&cv), Arc::clone(&exited));
        let helper = std::thread::spawn(move || drive(hh, rh, cvh, exh));
        app.run();
        exited.store(true, Ordering::Release);
        cv.notify_all();
        let helper_panicked = match helper.join() {
            Ok(()) => false,
            Err(err) => {
                eprintln!("stall-check: helper thread panicked: {err:?}");
                true
            }
        };
        if let Some(err) = handle.window_error() {
            eprintln!("stall-check: window error: {err}");
            return ExitCode::FAILURE;
        }
        let g = lock(&rec);
        let hz = g.refresh_hz.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.2}Hz"));
        let fb_tag = if g.any_fb { "available" } else { "n/a" };
        let helper_n = g.trials.iter().filter(|t| !t.block_ui).count();
        let ui_n = g.trials.len().saturating_sub(helper_n);
        let complete = g.ready && !helper_panicked && g.trials.len() == EXPECTED_TRIALS && helper_n == EXPECTED_PER_ARM && ui_n == EXPECTED_PER_ARM;
        if complete {
            println!("stall-check (50ms): trials={} ({}xABBA) threaded={} refresh={hz} drawn={} fb={fb_tag}", g.trials.len(), ABBA_BLOCKS, g.threaded, g.drawn_total);
        } else {
            eprintln!("stall-check: INCOMPLETE RUN ({}/{} trials; helper={}/{}, ui={}/{}, ready={}) threaded={} refresh={hz} drawn={} fb={fb_tag}", g.trials.len(), EXPECTED_TRIALS, helper_n, EXPECTED_PER_ARM, ui_n, EXPECTED_PER_ARM, g.ready, g.threaded, g.drawn_total);
        }
        let (mut ctrl, mut stall, mut cm, mut sm, mut c_miss, mut s_miss) = (Vec::new(), Vec::new(), 0, 0, 0u64, 0u64);
        for (i, t) in g.trials.iter().enumerate() {
            let (start_s, end_s) = match t.window_s { Some((a, b)) => (Some(a), Some(b)), None => (None, None) };
            let win = StallTrialWindow {
                start: t.start, nominal_duration: STALL_DURATION, actual_callback: t.actual_cb,
                start_s, end_s, evicted_before: t.ev_before, evicted_after: t.ev_after,
            };
            let s = analyze_stall_trial(&win, &g.samples, &g.attempts, &g.feedback);
            let missed = t.missed_after.map_or(0, |a| a.saturating_sub(t.missed_before));
            let tag = if t.block_ui { "ui-sleep" } else { "helper  " };
            let s1 = if s.unresolved_stage1 { "n/a".to_owned() } else { format!("w={} x={} ev={} missed={missed}", s.worker_samples, s.worker_distinct_x, s.worker_evictions) };
            let unk = if s.has_unknown_between_positives { "*" } else { "" };
            let s3 = if s.feedback_availability == FeedbackAvailability::Unavailable {
                "n/a".to_owned()
            } else {
                format!("pre={} post={} none={} unrep={} gap={}{unk} fresh={}", s.pre_entry_positive_presents, s.post_entry_positive_presents, s.drawn_none_reported, s.drawn_unreported, fmt_ms(s.largest_positive_gap_ms), fmt_ms(s.first_fresh_present_ms))
            };
            println!("  #{:02} [{tag}] moved={} cb={:.2}ms | s1 {s1} | s2 d={} u={} sk={} | s3 {s3}", i + 1, t.moved, s.actual_callback_ms, s.drawn, s.unchanged, s.skipped_total());
            if t.block_ui { sm += usize::from(t.moved); if !s.unresolved_stage1 { s_miss = s_miss.saturating_add(missed); } stall.push(s); }
            else { cm += usize::from(t.moved); if !s.unresolved_stage1 { c_miss = c_miss.saturating_add(missed); } ctrl.push(s); }
        }
        if !complete { return ExitCode::FAILURE; }
        print_arm("helper-sleep", &summarize_arm(&ctrl), cm, c_miss);
        print_arm("ui-sleep    ", &summarize_arm(&stall), sm, s_miss);
        ExitCode::SUCCESS
    }
}

fn main() -> std::process::ExitCode {
    if std::env::args().any(|a| a == "--summary") { run_summary(); return std::process::ExitCode::SUCCESS; }
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::args().any(|a| a == "--stall-check") { return stall_check::run(); }
    App::new(app_spec()).run();
    std::process::ExitCode::SUCCESS
}
