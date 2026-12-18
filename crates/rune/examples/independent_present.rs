//! Live Phase 1b independent presentation example rendering real opt-in retained 2D layers inside
//! a Rune window (`El::retained_layer`), with:
//! - Two crossing spring-animated retained cards (front card uses isolated group opacity `0.75`).
//! - A scrollable retained card stack clamped strictly to its contiguous `PopulatedRange`.
//! - A toggleable popover overlay painted ABOVE the retained layers proving z-order hit blocking.
//! - A "Stall 50 ms" button that flips motion and defers a 50 ms UI sleep by 95 ms via
//!   `Tx::wake_at_key` + `AppSpec::poll` so the stall fires after retained motion has started.
//! - Optional `--summary` CLI flag running the deterministic inline + native 50 ms stall readout
//!   (works without `layer-effects`).
//! - Optional `--stall-check` native CLI flag (requires `layer-effects` / `PresentBridge::ENABLED`)
//!   running 3 ABBA blocks (12 trials) and reporting
//!   worker samples, host `Drawn`/`Skipped`/`Unchanged` attempts, and `on_frame_presented` gaps.
//! - Optional `--single-layer` CLI flag rendering only the opaque `card_back` retained layer
//!   opted into `with_independent_present(s.threaded)` (omitting `on_frame_drawn` during
//!   `--stall-check` so macOS direct Metal can lease off-UI-thread `PoseOnly` presentation).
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
    single_layer: bool,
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
            single_layer: false,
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
        .with_threaded(s.threaded)
        .with_independent_present(s.single_layer && s.threaded);

    if s.single_layer {
        return col()
            .w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("card_back")
                    .absolute(30.0, 24.0)
                    .size(190.0, 96.0)
                    .fill(CARD_BACK)
                    .on_press(|s: &mut DemoState| s.back_hits += 1)
                    .retained_layer(back_spec),
            );
    }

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

fn app_spec(single_layer: bool) -> AppSpec<DemoState> {
    let init: fn() -> DemoState = if single_layer {
        || DemoState {
            single_layer: true,
            ..DemoState::default()
        }
    } else {
        DemoState::default
    };
    AppSpec {
        poll: Some(poll),
        ..AppSpec::new("Independent Presentation (Retained Layers)", (680.0, 590.0), init, view)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[path = "independent_present/stall_check.rs"]
mod stall_check;

fn main() -> std::process::ExitCode {
    if std::env::args().any(|a| a == "--summary") {
        run_summary();
        return std::process::ExitCode::SUCCESS;
    }
    let single_layer = std::env::args().any(|a| a == "--single-layer");
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::args().any(|a| a == "--stall-check") {
        return stall_check::run(single_layer);
    }
    App::new(app_spec(single_layer)).run();
    std::process::ExitCode::SUCCESS
}
