//! Integration tests for Phase 1b independent presentation host wiring, real `Instance`
//! composition, z-order `overlay_occluders` hit-testing, automatic `LayerTraits` fallback,
//! and strictly lazy zero-cost idle behavior.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use rune_motion::{Spring, Vec2};
use rune_paint::{Instance, Kind, NO_CLIP};

use super::FrameStatus;
use super::PresentRect;
use super::PresenterFeedback;
use super::{CompositingMode, FallbackReason, LayerTraits, RetainedLayerId};
use super::{HitOutcome, HitQuery};
use super::{LayerContentKey, RetainedLayerContent, RetainedLayerSpec};
use crate::{Color, Cx, El, Env, Phase, PresentedOutcome, Runtime, el, text};
use rune_present::composite::{
    CompositeShifts, append_sampled_layer_instances, composite_presented_instances,
    normalize_outer_clip,
};

const BG: Color = Color {
    r: 0.05,
    g: 0.06,
    b: 0.09,
    a: 1.0,
};
const RED: Color = Color {
    r: 0.85,
    g: 0.22,
    b: 0.25,
    a: 1.0,
};
const BLUE: Color = Color {
    r: 0.20,
    g: 0.48,
    b: 0.92,
    a: 1.0,
};
const GREEN: Color = Color {
    r: 0.18,
    g: 0.72,
    b: 0.42,
    a: 1.0,
};
const POPOVER_BG: Color = Color {
    r: 0.16,
    g: 0.18,
    b: 0.24,
    a: 0.96,
};

fn click_at<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    let _ = rt.frame(0.0);
}

#[test]
fn struct_sizes_stay_pinned() {
    assert_eq!(core::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert_eq!(
        core::mem::size_of::<crate::runtime::Node>(),
        136,
        "Node must remain 136 bytes"
    );
}

#[test]
fn zero_cost_and_no_executor_when_no_retained_layers() {
    struct Plain {
        clicks: u32,
    }
    fn view(_: &Plain, _: &mut Cx<Plain>) -> El {
        el().w_full().h_full().fill(BG).child(
            el().key("btn")
                .absolute(20.0, 20.0)
                .size(100.0, 40.0)
                .fill(BLUE)
                .on_press(|s: &mut Plain| s.clicks += 1),
        )
    }

    let mut rt = Runtime::new(
        Plain { clicks: 0 },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    assert!(!rt.present_has_active_executor());
    assert!(!rt.present_is_threaded());
    assert_eq!(rt.present_worker_wakeups(), 0);
    assert!(rt.present_latest_frame().is_none());
    assert!(!rt.core().wants_present_feedback());
    assert!(!rt.core().has_pending_present_confirmations());
    assert!(rt.core().retained_present_wake_deadline().is_none());

    click_at(&mut rt, 50.0, 40.0);
    assert_eq!(rt.state.clicks, 1);
    assert!(!rt.present_has_active_executor());
}

#[test]
fn retained_layer_composites_translation_snapping_clip_and_isolated_group_opacity() {
    struct Scene {
        tx: f32,
        ty: f32,
        opacity: f32,
    }
    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(7))
            .with_translation(Vec2::new(s.tx, s.ty))
            .with_opacity(s.opacity);
        el().w_full().h_full().fill(BG).child(
            el().key("card")
                .absolute(40.0, 50.0)
                .size(120.0, 80.0)
                .fill(RED)
                .child(
                    el().key("inner")
                        .absolute(10.0, 10.0)
                        .size(40.0, 40.0)
                        .fill(BLUE),
                )
                .retained_layer(spec),
        )
    }

    // Use 2.0x DPI and fractional settled translation to prove whole-device-pixel snapping!
    let mut rt = Runtime::new(
        Scene {
            tx: 100.2,
            ty: 24.3,
            opacity: 0.5,
        },
        view,
        (600.0, 400.0),
        Env::new(true, 2.0),
    );
    let _ = rt.frame(0.0);
    assert!(rt.present_has_active_executor());

    let frame = rt.present_latest_frame().unwrap();
    let sample = frame.layer(RetainedLayerId(7)).unwrap();
    assert!(matches!(
        sample.compositing,
        CompositingMode::IsolatedGroup { group_opacity } if (group_opacity - 0.5).abs() < 1e-4
    ));

    // Verify real Instance stream wraps unmodified full-alpha children in Kind::Layer .. Kind::LayerEnd.
    let layer_pos = rt
        .instances
        .iter()
        .position(|inst| inst.kind() == Some(Kind::Layer))
        .expect("isolated group opacity must emit Kind::Layer begin_layer");
    let end_pos = rt
        .instances
        .iter()
        .position(|inst| inst.kind() == Some(Kind::LayerEnd))
        .expect("isolated group opacity must emit Kind::LayerEnd");
    assert!(
        end_pos > layer_pos + 2,
        "must contain both card and inner rects inside isolated layer"
    );
    let begin = rt.instances[layer_pos];
    assert!((begin.fill[3] - 0.5).abs() < 1e-4);

    // Children inside isolated group keep full authored alpha (1.0), never naively multiplied!
    let card_inst = rt.instances[layer_pos + 1];
    let inner_inst = rt.instances[layer_pos + 2];
    assert!((card_inst.fill[3] - 1.0).abs() < 1e-4);
    assert!((inner_inst.fill[3] - 1.0).abs() < 1e-4);

    // Settled translation at 2x DPI: 100.2 * 2 = 200.4 -> rounds to 200 px; 40 * 2 + 200 = 280 px.
    // 24.3 * 2 = 48.6 -> rounds to 49 px; 50 * 2 + 49 = 149 px.
    assert_eq!(
        card_inst.rect[0].fract(),
        0.0,
        "x must snap to whole device pixel"
    );
    assert_eq!(
        card_inst.rect[1].fract(),
        0.0,
        "y must snap to whole device pixel"
    );
    assert!((card_inst.rect[0] - 280.0).abs() < 1e-3);
    assert!((card_inst.rect[1] - 149.0).abs() < 1e-3);
    assert!((inner_inst.rect[0] - 300.0).abs() < 1e-3);
    assert!((inner_inst.rect[1] - 169.0).abs() < 1e-3);

    // Test outer-clip normalization + sliding into view: captured instance clipped at x=0 moves +60px
    // without chopping pixels 0..60.
    let mut sample_inst = Instance {
        rect: [-20.0, 0.0, 100.0, 40.0],
        clip: [0.0, 0.0, 400.0, 200.0],
        params: [0.0, rune_paint::KIND_RECT, 0.0, 0.0],
        fill: [1.0, 0.0, 0.0, 1.0],
        ..bytemuck::Zeroable::zeroed()
    };
    normalize_outer_clip(
        core::slice::from_mut(&mut sample_inst),
        [0.0, 0.0, 400.0, 200.0],
    );
    assert_eq!(sample_inst.clip, NO_CLIP);

    let content = RetainedLayerContent {
        key: LayerContentKey(1),
        layer_id: RetainedLayerId(7),
        root_node: rune_motion::NodeId(1),
        base_bounds: PresentRect::new(-20.0, 0.0, 100.0, 40.0),
        base_clip: PresentRect::new(0.0, 0.0, 400.0, 200.0),
        base_scroll_offset: Vec2::ZERO,
        dpi_scale: 1.0,
        instances: Arc::new(vec![sample_inst]),
        marks: None,
        z_slot: 1,
        surface_slot: 0,
        hit_slot: 0,
        wheel_slot: 0,
        help_slot: 0,
        drop_slot: 0,
        overlay_slot: 0,
        overlay_occluders: Vec::new(),
        occluders_overflowed: false,
        targets: Vec::new(),
        wheel_targets: Vec::new(),
        help_targets: Vec::new(),
        overlay_local_rects: Vec::new(),
        glyph_pages_mask: 0,
        painted_coverage: super::PaintedCoverage::default(),
        virtual_window: None,
        scroll_chrome: None,
        scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        stationary_targets: Default::default(),
        has_stationary_targets: false,
        content_hash: 1,
    };
    let mut shifts = CompositeShifts::default();
    let mut composed = Vec::new();
    let base = vec![
        Instance {
            params: [0.0, rune_paint::KIND_RECT, 0.0, 0.0],
            ..bytemuck::Zeroable::zeroed()
        },
        Instance {
            params: [0.0, rune_paint::KIND_RECT, 0.0, 0.0],
            ..bytemuck::Zeroable::zeroed()
        },
    ];
    let mut moved_sample = *sample;
    moved_sample.compositing = CompositingMode::Direct;
    moved_sample.opacity = 1.0;
    moved_sample.snapped_translation = Vec2::new(60.0, 0.0);
    moved_sample.clip_rect = PresentRect::new(0.0, 0.0, 400.0, 200.0);
    moved_sample.visible_bounds = Some(PresentRect::new(40.0, 0.0, 100.0, 40.0));
    let mut single_out = Vec::new();
    let n = append_sampled_layer_instances(
        &moved_sample,
        &content,
        PresentRect::new(0.0, 0.0, 400.0, 200.0),
        1.0,
        &mut single_out,
        None,
    );
    assert_eq!(n, 1);
    assert_eq!(single_out[0].rect[0], 40.0);
    assert_eq!(single_out[0].clip, [0.0, 0.0, 400.0, 200.0]);

    let mut frame_copy = (*frame).clone();
    frame_copy.layers = vec![moved_sample];
    frame_copy.viewport = PresentRect::new(0.0, 0.0, 400.0, 200.0);
    frame_copy.dpi_scale = 1.0;
    composite_presented_instances(
        &base,
        None,
        &frame_copy,
        &[content],
        &mut composed,
        None,
        &mut shifts,
    );
    assert_eq!(composed.len(), 3);
    assert_eq!(shifts.offset_for(0), 0);
    assert_eq!(shifts.offset_for(1), 2);
}

#[test]
fn popover_and_modal_above_retained_layer_win_pointer_hits_and_preserve_sandwich_order() {
    struct AppState {
        bg_clicks: u32,
        back_clicks: u32,
        mid_clicks: u32,
        front_clicks: u32,
        popover_clicks: u32,
        show_popover: bool,
        show_cover_only: bool,
        show_modal: bool,
        last_local: Option<[f32; 2]>,
    }

    fn view(s: &AppState, _: &mut Cx<AppState>) -> El {
        let mut root = el()
            .w_full()
            .h_full()
            .fill(BG)
            // z=0: background button under base AND presented positions
            .child(
                el().key("bg_btn")
                    .absolute(0.0, 0.0)
                    .size(500.0, 300.0)
                    .fill(BG)
                    .on_press(|s: &mut AppState| s.bg_clicks += 1),
            )
            // z=1: back retained layer (base x=20, translated +180 -> presented x=200..320, y=40..120)
            .child(
                el().key("back_retained")
                    .absolute(20.0, 40.0)
                    .size(120.0, 80.0)
                    .fill(RED)
                    .on_press(|s: &mut AppState| s.back_clicks += 1)
                    .on_drag(|s: &mut AppState, d, _| {
                        if d.phase == Phase::Down {
                            s.last_local = Some([d.x, d.y]);
                        }
                    })
                    .retained_layer(
                        RetainedLayerSpec::new(RetainedLayerId(1))
                            .with_translation(Vec2::new(180.0, 0.0)),
                    ),
            )
            // z=2: middle normal UI button covering x=250..360, y=40..120 (ABOVE back, BELOW front)
            .child(
                el().key("mid_btn")
                    .absolute(250.0, 40.0)
                    .size(110.0, 80.0)
                    .fill(GREEN)
                    .on_press(|s: &mut AppState| s.mid_clicks += 1),
            )
            // z=3: front retained layer (base x=400, translated -110 -> presented x=290..410, y=40..120)
            .child(
                el().key("front_retained")
                    .absolute(400.0, 40.0)
                    .size(120.0, 80.0)
                    .fill(BLUE)
                    .on_press(|s: &mut AppState| s.front_clicks += 1)
                    .retained_layer(
                        RetainedLayerSpec::new(RetainedLayerId(2))
                            .with_translation(Vec2::new(-110.0, 0.0)),
                    ),
            );

        if s.show_popover {
            // z=4: popover button painted ABOVE BOTH retained layers at x=190..330, y=30..130
            root = root.child(
                el().key("popover")
                    .absolute(190.0, 30.0)
                    .size(140.0, 100.0)
                    .fill(POPOVER_BG)
                    .on_press(|s: &mut AppState| s.popover_clicks += 1),
            );
        }
        if s.show_cover_only {
            // z=4: non-clickable `.hit()` popover panel blocking hits beneath it
            root = root.child(
                el().key("cover")
                    .absolute(190.0, 30.0)
                    .size(140.0, 100.0)
                    .fill(POPOVER_BG)
                    .hit(),
            );
        }
        if s.show_modal {
            root = root.child(
                el().key("modal")
                    .absolute(420.0, 200.0)
                    .size(60.0, 60.0)
                    .fill(POPOVER_BG)
                    .modal(true, |s: &mut AppState| s.show_modal = false),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        AppState {
            bg_clicks: 0,
            back_clicks: 0,
            mid_clicks: 0,
            front_clicks: 0,
            popover_clicks: 0,
            show_popover: false,
            show_cover_only: false,
            show_modal: false,
            last_local: None,
        },
        view,
        (600.0, 320.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);

    // 1. Clicking back_retained's OLD base position (x=50, y=70) hits background, NOT back_retained!
    click_at(&mut rt, 50.0, 70.0);
    assert_eq!(rt.state.bg_clicks, 1);
    assert_eq!(rt.state.back_clicks, 0);

    // 2. Clicking back_retained's PRESENTED position (x=220, y=70) hits back_retained with local (20, 30)!
    click_at(&mut rt, 220.0, 70.0);
    assert_eq!(rt.state.back_clicks, 1);
    assert_eq!(rt.state.last_local, Some([20.0, 30.0]));

    // 3. Sandwich order: x=270 overlaps back_retained (z=1) AND mid_btn (z=2) -> mid_btn wins!
    click_at(&mut rt, 270.0, 70.0);
    assert_eq!(rt.state.mid_clicks, 1);
    assert_eq!(rt.state.back_clicks, 1);

    // 4. Sandwich order: x=305 overlaps back (z=1), mid (z=2), AND front_retained (z=3) -> front wins!
    click_at(&mut rt, 305.0, 70.0);
    assert_eq!(rt.state.front_clicks, 1);
    assert_eq!(rt.state.mid_clicks, 1);

    // 5. Popover above BOTH retained layers wins hits AND populates overlay_occluders!
    rt.state.show_popover = true;
    rt.invalidate();
    let _ = rt.frame(0.0);
    let front_content = rt.present_layer_content(RetainedLayerId(2)).unwrap();
    assert!(
        !front_content.overlay_occluders.is_empty(),
        "popover painted after front retained layer must populate overlay_occluders"
    );
    // Direct `present_hit_test` yields cleanly under the popover!
    assert!(matches!(
        rt.present_hit_test(&HitQuery::press(Vec2::new(305.0, 70.0), rt.clock)),
        HitOutcome::Miss { .. }
    ));
    click_at(&mut rt, 305.0, 70.0);
    assert_eq!(rt.state.popover_clicks, 1);
    assert_eq!(rt.state.front_clicks, 1);
    click_at(&mut rt, 220.0, 70.0);
    assert_eq!(rt.state.popover_clicks, 2);
    assert_eq!(rt.state.back_clicks, 1);

    // 6. Bare non-clickable `.hit()` cover panel above retained layer STILL blocks clicks underneath!
    rt.state.show_popover = false;
    rt.state.show_cover_only = true;
    rt.invalidate();
    let _ = rt.frame(0.0);
    click_at(&mut rt, 220.0, 70.0);
    assert_eq!(rt.state.back_clicks, 1);

    // 7. Modal isolation blocks retained layers outside the modal!
    rt.state.show_cover_only = false;
    rt.state.show_modal = true;
    rt.invalidate();
    let _ = rt.frame(0.0);
    assert!(matches!(
        rt.present_hit_test(&HitQuery::press(Vec2::new(220.0, 70.0), rt.clock)),
        HitOutcome::Miss { .. }
    ));
    click_at(&mut rt, 220.0, 70.0);
    assert_eq!(rt.state.back_clicks, 1);
    assert!(!rt.state.show_modal, "clicking outside dismissed modal");
}

#[test]
fn unsupported_layer_traits_fall_back_gracefully_without_double_drawing() {
    struct FallbackState {
        mode: u8, // 0 = eligible, 1 = backdrop_blur, 2 = clip_rounded, 3 = explicit IME/external trait
        clicks: u32,
    }
    fn view(s: &FallbackState, _: &mut Cx<FallbackState>) -> El {
        let mut spec =
            RetainedLayerSpec::new(RetainedLayerId(42)).with_translation(Vec2::new(150.0, 0.0));
        let mut card = el()
            .key("card")
            .absolute(20.0, 20.0)
            .size(100.0, 60.0)
            .fill(RED)
            .on_press(|s: &mut FallbackState| s.clicks += 1);
        match s.mode {
            1 => card = card.backdrop_blur(8.0),
            2 => card = card.clip_rounded(12.0),
            3 => spec = spec.with_traits(LayerTraits::SUPPORTED_2D.with_composing_ime()),
            _ => {}
        }
        el().w_full()
            .h_full()
            .fill(BG)
            .child(card.retained_layer(spec))
    }

    let mut rt = Runtime::new(
        FallbackState { mode: 0, clicks: 0 },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    assert!(rt.present_layer_content(RetainedLayerId(42)).is_some());
    assert!(
        rt.present_latest_frame()
            .unwrap()
            .layer(RetainedLayerId(42))
            .is_some()
    );

    // Switch to backdrop_blur -> stale retained layer MUST be removed (no double-draw!),
    // standard paint renders at base x=20, and LayerFallback feedback reports BackdropBlur.
    rt.state.mode = 1;
    rt.invalidate();
    let _ = rt.frame(0.0);
    assert!(rt.present_layer_content(RetainedLayerId(42)).is_none());
    assert!(
        rt.present_latest_frame()
            .unwrap()
            .layer(RetainedLayerId(42))
            .is_none()
    );
    let fb = rt.present_drain_feedback();
    assert!(
        fb.iter().any(|item| matches!(
            item,
            PresenterFeedback::LayerFallback(r)
                if r.layer == RetainedLayerId(42) && r.reason == FallbackReason::BackdropBlur
        )),
        "expected BackdropBlur fallback feedback, got {fb:?}"
    );
    // Standard paint fallback preserves the layer's live translation (+150 -> x=170..270)
    // without jumping back to base x=20..120!
    click_at(&mut rt, 50.0, 50.0);
    assert_eq!(rt.state.clicks, 0);
    click_at(&mut rt, 190.0, 50.0);
    assert_eq!(rt.state.clicks, 1);

    // clip_rounded -> NonRectangularClip fallback.
    rt.state.mode = 2;
    rt.invalidate();
    let _ = rt.frame(0.0);
    let fb = rt.present_drain_feedback();
    assert!(fb.iter().any(|item| matches!(
        item,
        PresenterFeedback::LayerFallback(r) if r.reason == FallbackReason::NonRectangularClip
    )));

    // Explicit ComposingIme trait -> ComposingIme fallback.
    rt.state.mode = 3;
    rt.invalidate();
    let _ = rt.frame(0.0);
    let fb = rt.present_drain_feedback();
    assert!(fb.iter().any(|item| matches!(
        item,
        PresenterFeedback::LayerFallback(r) if r.reason == FallbackReason::ComposingIme
    )));
}

#[test]
fn spring_motion_recomposites_without_rebuilding_view_and_host_feedback_transitions_status() {
    struct AnimState {
        moved: bool,
        views: Rc<Cell<u32>>,
    }
    fn view(s: &AnimState, _: &mut Cx<AnimState>) -> El {
        s.views.set(s.views.get() + 1);
        let target = if s.moved {
            Vec2::new(200.0, 0.0)
        } else {
            Vec2::ZERO
        };
        let spec = RetainedLayerSpec::new(RetainedLayerId(9))
            .with_translation_spring(target, Spring::new(0.25, 0.0));
        el().w_full().h_full().fill(BG).child(
            el().key("chip")
                .absolute(10.0, 20.0)
                .size(80.0, 40.0)
                .fill(BLUE)
                .child(text("Glide").color(Color {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                }))
                .retained_layer(spec),
        )
    }

    let views = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        AnimState {
            moved: false,
            views: Rc::clone(&views),
        },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let f0 = rt.present_latest_frame().unwrap().frame_id;
    assert_eq!(rt.present_frame_status(f0), Some(FrameStatus::Submitted));

    // Verify drawable outcome correlation: Presented(None) leaves Submitted; Presented(Some) confirms;
    // Discarded marks Discarded.
    let epoch = rt.core().paint.present.as_deref().unwrap().epoch();
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_host_frame_encoded(Some(1), Some(100), Some(epoch));
    assert!(
        !rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .apply_drawable_outcome(100, PresentedOutcome::Presented(None))
    );
    assert_eq!(rt.present_frame_status(f0), Some(FrameStatus::Submitted));

    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_host_frame_encoded(Some(2), Some(101), Some(epoch));
    assert!(
        rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .apply_drawable_outcome(101, PresentedOutcome::Presented(Some(epoch)))
    );
    assert_eq!(rt.present_frame_status(f0), Some(FrameStatus::Confirmed));

    // Trigger spring motion once, then advance headless frames: root view must NOT re-run!
    rt.state.moved = true;
    rt.invalidate();
    let animating_start = rt.frame(0.0);
    assert!(
        animating_start,
        "active spring must report animating = true"
    );
    let views_after_commit = views.get();
    let x_start = rt
        .instances
        .iter()
        .find(|i| i.rect[2] == 80.0)
        .unwrap()
        .rect[0];

    let _ = rt.frame(0.05);
    assert_eq!(
        views.get(),
        views_after_commit,
        "retained spring step must re-composite without re-running view()"
    );
    let x_mid = rt
        .instances
        .iter()
        .find(|i| i.rect[2] == 80.0)
        .unwrap()
        .rect[0];
    assert!(
        x_mid > x_start + 5.0 && x_mid < 210.0,
        "expected mid-flight x, got {x_mid}"
    );

    let f_mid = rt.present_latest_frame().unwrap().frame_id;
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_host_frame_encoded(Some(3), Some(102), None);
    assert!(
        rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .apply_drawable_outcome(102, PresentedOutcome::Discarded)
    );
    assert_eq!(rt.present_frame_status(f_mid), Some(FrameStatus::Discarded));

    // Step until settled -> animating returns false and final x snaps to 210.0!
    let mut settled = false;
    for _ in 0..80 {
        if !rt.frame(0.05) {
            settled = true;
            break;
        }
    }
    assert!(settled, "retained spring must settle cleanly");
    assert_eq!(views.get(), views_after_commit);
    let x_end = rt
        .instances
        .iter()
        .find(|i| i.rect[2] == 80.0)
        .unwrap()
        .rect[0];
    assert!(
        (x_end - 210.0).abs() < 1e-3,
        "expected settled x=210, got {x_end}"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn threaded_bridge_starts_lazily_and_tears_down_on_unmount_and_rest() {
    struct Toggle {
        active: bool,
    }
    fn view(s: &Toggle, _: &mut Cx<Toggle>) -> El {
        let mut root = el().w_full().h_full().fill(BG);
        if s.active {
            root = root.child(
                el().key("threaded_card")
                    .absolute(30.0, 30.0)
                    .size(100.0, 60.0)
                    .fill(GREEN)
                    .retained_layer(
                        RetainedLayerSpec::new(RetainedLayerId(88))
                            .with_translation(Vec2::new(50.0, 10.0))
                            .with_threaded(true),
                    ),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        Toggle { active: false },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    assert!(!rt.present_has_active_executor());

    // Opting in spawns ThreadedPresenter lazily and moves real instances once entrance opacity lifts.
    rt.state.active = true;
    rt.invalidate();
    let _ = rt.frame(0.5);
    assert!(rt.present_has_active_executor());
    assert!(rt.present_is_threaded());
    assert!(
        rt.instances
            .iter()
            .any(|i| (i.rect[0] - 80.0).abs() < 1e-3 && (i.rect[1] - 40.0).abs() < 1e-3),
        "expected threaded card instance at (80, 40), got {:?}",
        rt.instances.iter().map(|i| i.rect).collect::<Vec<_>>()
    );

    // Unmounting the last retained layer and resting joins the worker thread and frees the bridge.
    rt.state.active = false;
    rt.invalidate();
    let _ = rt.frame(0.5);
    let _ = rt.frame(0.5);
    rt.rest();
    assert!(!rt.present_has_active_executor());
    assert_eq!(rt.present_worker_wakeups(), 0);
}

#[test]
fn retained_only_help_triggers_help_changes_without_base_help_hits() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().fill(BG).child(
            el().key("ret_help_only")
                .absolute(10.0, 10.0)
                .size(90.0, 40.0)
                .fill(BLUE)
                .help("Retained tooltip")
                .retained_layer(
                    RetainedLayerSpec::new(RetainedLayerId(120))
                        .with_translation(Vec2::new(140.0, 50.0)),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (360.0, 200.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);

    // Confirm zero base help hits (only the retained layer holds a help target).
    let (base_help, ret_help, _, _) = rt.core().test_probe_help_state();
    assert!(!base_help);
    assert!(ret_help);

    // Hovering the base (untranslated) box does not trigger a tooltip change.
    rt.pointer_move(40.0, 25.0);
    assert!(!rt.core().test_probe_help_state().2);

    // Hovering the presented position [150..240, 60..100] wakes idle-frame help tracking.
    rt.pointer_move(190.0, 80.0);
    assert!(
        rt.core().test_probe_help_state().2,
        "help_changes() must detect retained-only help targets on idle frames"
    );
    let _ = rt.frame(0.0);
    let _ = rt.frame(1.0);
    assert!(
        rt.core().test_probe_help_state().3,
        "tooltip state machine must enter/open for retained-only help target"
    );
}

#[test]
fn retained_help_child_inside_clickable_parent_is_uncovered_while_later_sibling_covers_it() {
    struct State {
        parent_clicks: usize,
        blocker_clicks: usize,
        show_blocker: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut parent = el()
            .key("click_parent")
            .absolute(10.0, 10.0)
            .size(120.0, 60.0)
            .fill(BLUE)
            .on_press(|s: &mut State| s.parent_clicks += 1)
            .child(
                el().key("help_child")
                    .absolute(10.0, 10.0)
                    .size(80.0, 30.0)
                    .fill(GREEN)
                    .help("Child inside clickable parent"),
            );
        if s.show_blocker {
            parent = parent.child(
                el().key("later_blocker")
                    .absolute(10.0, 10.0)
                    .size(80.0, 30.0)
                    .fill(RED)
                    .on_press(|s: &mut State| s.blocker_clicks += 1),
            );
        }
        el().w_full().h_full().fill(BG).child(parent.retained_layer(
            RetainedLayerSpec::new(RetainedLayerId(121)).with_translation(Vec2::new(100.0, 30.0)),
        ))
    }

    let mut rt = Runtime::new(
        State {
            parent_clicks: 0,
            blocker_clicks: 0,
            show_blocker: false,
        },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);

    // Presented child rect is [120..200, 50..80]; clicking still hits parent, and hovering shows tooltip!
    rt.pointer_move(150.0, 65.0);
    assert!(
        rt.core().test_probe_help_state().2,
        "clickable retained ancestor must NOT mark its .help(...) child covered"
    );
    let _ = rt.frame(0.0);
    let _ = rt.frame(1.0);
    assert!(
        rt.core().test_probe_help_state().3,
        "tooltip must open on .help(...) child inside clickable retained parent"
    );

    // Adding a later clickable sibling above the child MUST cover/suppress the child's tooltip.
    rt.state.show_blocker = true;
    rt.invalidate();
    let _ = rt.frame(0.0);
    let _ = rt.frame(1.0);
    assert!(
        !rt.core().test_probe_help_state().3,
        "later clickable sibling painted above .help(...) child must cover it"
    );
}

#[test]
fn bridge_prunes_retired_layer_and_target_generations_with_monotonic_floor() {
    struct State {
        base_id: u64,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().w_full().h_full().fill(BG);
        for offset in 0..8u64 {
            let id = s.base_id + offset;
            root = root.child(
                el().key(format!("row-{id}"))
                    .absolute(0.0, (offset as f32) * 10.0)
                    .size(80.0, 8.0)
                    .fill(BLUE)
                    .on_press(|_: &mut State| {})
                    .retained_layer(RetainedLayerSpec::new(RetainedLayerId(id))),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State { base_id: 1 },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let initial_gen = rt
        .core()
        .paint
        .present
        .as_deref()
        .unwrap()
        .latest_frame()
        .unwrap()
        .layer(RetainedLayerId(1))
        .unwrap()
        .generation;

    // Churn 600+ distinct layer IDs so retired entries exceed the 512 ceiling and trigger pruning.
    for batch in 1..=80u64 {
        rt.state.base_id = 1 + batch * 8;
        rt.invalidate();
        let _ = rt.frame(0.0);
    }

    let (layer_len, target_len) = rt.core().paint.present.as_deref().unwrap().gen_table_lens();
    assert!(
        layer_len <= 8 + 512,
        "layer_gens must stay bounded during churn, got {layer_len}"
    );
    assert!(
        target_len <= 8 + 4_096,
        "target_gens must stay bounded during churn, got {target_len}"
    );

    // Rest prunes all retired entries down to live set only.
    rt.rest();
    let (layer_len_rest, target_len_rest) =
        rt.core().paint.present.as_deref().unwrap().gen_table_lens();
    assert_eq!(layer_len_rest, 8);
    assert_eq!(target_len_rest, 8);

    // Re-inserting previously pruned RetainedLayerId(1) must get a strictly higher generation!
    rt.state.base_id = 1;
    rt.invalidate();
    let _ = rt.frame(0.0);
    let reinserted_gen = rt
        .core()
        .paint
        .present
        .as_deref()
        .unwrap()
        .latest_frame()
        .unwrap()
        .layer(RetainedLayerId(1))
        .unwrap()
        .generation;
    assert!(
        reinserted_gen.0 > initial_gen.0,
        "pruned layer ID must never reuse an earlier generation ({reinserted_gen:?} <= {initial_gen:?})"
    );
}
