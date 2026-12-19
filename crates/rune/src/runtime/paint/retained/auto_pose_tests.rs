//! Unit tests for lazy auto-armed `PoseOnly` scrollports, stationary release + multi-viewport
//! switching, `after_presented` decoupling and completion/abort draining, in-certificate
//! programmatic `Tx::scroll_to_y` end-to-end routing, and disjoint offscreen image shelf uploads.

use rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test;
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::frame::after_presented::{AfterPresentedTracker, WaitKind};
use crate::pixels::{Backing, DirtyImages};
use crate::present::{PoseFastPathState, PoseRejectReason};
use crate::runtime::scroll::offset::ScrollRequest;
use crate::{
    Color, Cx, El, Env, GesturePhase, GrowthSpec, Pixels, PresentedOutcome, Runtime, ScrollSpec,
    SurfaceFit, TextStyle, WheelEvent, col, el, row, text,
};

const WIN_BG: Color = Color { r: 0.06, g: 0.08, b: 0.11, a: 1.0 };
const SCROLLER_BG: Color = Color { r: 0.12, g: 0.16, b: 0.23, a: 1.0 };
const BAND_A: Color = Color { r: 0.20, g: 0.34, b: 0.54, a: 1.0 };
const BAND_B: Color = Color { r: 0.25, g: 0.44, b: 0.36, a: 1.0 };

struct AutoScrollState {
    views: Rc<Cell<u64>>,
    rows: usize,
    backdrop_blur: bool,
    header_rev: u32,
    outcomes: Vec<PresentedOutcome>,
    tile: Option<Pixels>,
}

impl AutoScrollState {
    fn new(rows: usize) -> Self {
        Self {
            views: Rc::new(Cell::new(0)),
            rows,
            backdrop_blur: false,
            header_rev: 0,
            outcomes: Vec::new(),
            tile: None,
        }
    }
}

fn auto_scroll_view(s: &AutoScrollState, _: &mut Cx<AutoScrollState>) -> El {
    s.views.set(s.views.get() + 1);
    let tile = s.tile.clone();
    let blur = s.backdrop_blur;
    let list = col()
        .key("auto-rows")
        .w_full()
        .gap(4.0)
        .growth(GrowthSpec::default())
        .virtual_rows(
            s.rows,
            36.0,
            |_: &AutoScrollState, i| format!("row-{i}").into(),
            move |_: &AutoScrollState, i| {
                let bg = if i % 2 == 0 { BAND_A } else { BAND_B };
                let mut row_el = el().size(184.0, 32.0).fill(bg).clip_x().clip_y();
                if blur && i == 0 {
                    row_el = row_el.backdrop_blur(8.0);
                }
                if let Some(px) = &tile {
                    row_el = row_el.child(
                        el().absolute(4.0, 4.0)
                            .size(24.0, 24.0)
                            .pixels_fit(px, SurfaceFit::Fill),
                    );
                }
                row_el.child(
                    text(format!("row {i:04}"))
                        .font(TextStyle::new(12.0, 400.0))
                        .color(Color::WHITE),
                )
            },
        );
    el().w_full()
        .h_full()
        .fill(WIN_BG)
        .child(
            text(format!("hdr-{}", s.header_rev))
                .font(TextStyle::new(10.0, 400.0))
                .color(Color::WHITE),
        )
        .child(
            col()
                .key("auto-scroller")
                .absolute(20.0, 20.0)
                .size(200.0, 160.0)
                .fill(SCROLLER_BG)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
}

fn dual_scroll_view(_: &(), _: &mut Cx<()>) -> El {
    let make_pane = |sc_key: &'static str, list_key: &'static str| {
        let list = col()
            .key(list_key)
            .w_full()
            .gap(4.0)
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                32.0,
                move |_: &(), i| format!("{list_key}-{i}").into(),
                |_: &(), i| el().size(110.0, 28.0).fill(if i % 2 == 0 { BAND_A } else { BAND_B }),
            );
        col()
            .key(sc_key)
            .size(120.0, 160.0)
            .fill(SCROLLER_BG)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    };
    row()
        .w_full()
        .h_full()
        .gap(10.0)
        .fill(WIN_BG)
        .child(make_pane("pane-a", "rows-a"))
        .child(make_pane("pane-b", "rows-b"))
}

fn settle_initial<S: 'static>(rt: &mut Runtime<S>) {
    let _ = rt.frame(0.0);
    for _ in 0..32 {
        if !rt.frame(1.0 / 120.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn scroll_y_of<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .expect("scroll viewport node");
    let id = rt.core().tree.nodes[idx].id;
    rt.core().scroll.scrolls[&id].offset
}

fn arm_bridge_direct<S: 'static>(rt: &mut Runtime<S>, target_px: [u32; 2]) {
    let bridge = rt
        .core_mut()
        .paint
        .present
        .as_deref_mut()
        .expect("present bridge");
    let frame = bridge.latest_frame().expect("latest frame");
    let (armed, _) = bridge
        .plan_arm_single_layer(&frame, target_px, 1, 1)
        .expect("eligible single vertical virtual_rows layer must arm");
    let _ = bridge.commit_armed_pose(armed);
}

fn drain_all_atlas_uploads<S: 'static>(rt: &mut Runtime<S>) {
    let atlas = &mut rt.core_mut().images;
    let mut dirty = Vec::new();
    atlas.take_dirty_pages(&mut dirty);
    for p in dirty {
        atlas.drain_page_uploads(p, false, |_, _, _, _, _| {});
    }
}

#[test]
fn scroll_virtual_rows_without_retained_layer_lazily_auto_arms_and_releases_when_stationary() {
    let _spatial = guard_spatial_nodes_for_test(false);
    let mut rt = Runtime::new(
        AutoScrollState::new(300),
        auto_scroll_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    settle_initial(&mut rt);

    // 1. Stationary: zero presenter overhead and zero retained capture before any scroll.
    assert!(!rt.core().paint.has_presenter(), "stationary scrollport must not allocate presenter");
    assert!(!rt.core().tree.has_retained_layer, "stationary scrollport must stay passthrough");
    assert!(!rt.core().has_active_retained_layers());

    // 2. First scroll gesture lazily synthesizes the implicit retained scrollport & requests arm.
    rt.wheel_event(
        WheelEvent::new(0.0, -8.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    let _ = rt.frame(1.0 / 120.0);
    assert!(rt.core().has_active_retained_layers(), "scroll must lazily auto-arm virtual scrollport");
    let bridge = rt.core().paint.present.as_deref().expect("present bridge created on scroll");
    assert!(bridge.wants_lazy_pose_arm(), "lazy auto-arm must request GPU pose arm");
    assert_eq!(bridge.contents.len(), 1);
    assert!(bridge.contents[0].virtual_window.is_some());

    // 3. Once armed, subsequent wheel deltas execute via PoseOnly with 0 view rebuilds.
    arm_bridge_direct(&mut rt, [260, 220]);
    let views0 = rt.state.views.get();
    for _ in 0..3 {
        rt.wheel_event(
            WheelEvent::new(0.0, -6.0)
                .at(100.0, 100.0)
                .phase(GesturePhase::Moved)
                .precise(true),
        );
        assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
        let plan = rt
            .core_mut()
            .step_retained_pose_only([260, 220], 1, 1)
            .expect("auto-armed virtual scrollport must admit PoseOnly");
        rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .note_pose_submit_succeeded(plan.encoded_frame_id);
    }
    assert_eq!(rt.state.views.get(), views0, "0 view rebuilds on auto-armed PoseOnly frames");
    assert_eq!(rt.present_pose_telemetry().pose_only_frames, 3);

    // 4. After gesture ends and a stationary rebuild runs (without motion-gate instrumentation),
    //    auto-pose releases cleanly instead of staying perpetually active.
    rt.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .clear_lazy_pose_arm();
    let _ = rt.frame(0.06);
    rt.update(|s, _| s.header_rev += 1);
    let _ = rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.header_rev += 1);
    let _ = rt.frame(1.0 / 60.0);
    assert!(
        !rt.core().has_active_retained_layers(),
        "settled stationary scrollport must release auto-pose capture",
    );

    // 5. With two virtual viewports, scrolling pane A then settling lets pane B auto-arm later.
    let mut dual = Runtime::new((), dual_scroll_view, (260.0, 200.0), Env::new(true, 1.0));
    settle_initial(&mut dual);
    dual.wheel_event(WheelEvent::new(0.0, -10.0).at(60.0, 80.0).precise(true));
    let _ = dual.frame(1.0 / 60.0);
    assert!(dual.core().has_active_retained_layers());
    dual.core_mut().paint.present.as_deref_mut().unwrap().clear_lazy_pose_arm();
    let _ = dual.frame(1.0 / 60.0);
    dual.wheel_event(WheelEvent::new(0.0, -10.0).at(190.0, 80.0).precise(true));
    let _ = dual.frame(1.0 / 60.0);
    let pane_b_id = dual
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("pane-b"))
        .expect("pane-b node")
        .id;
    assert!(
        dual.core()
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.contents.len() == 1 && b.contents[0].root_node == pane_b_id),
        "second virtual viewport must auto-arm once first viewport settles",
    );

    // 6. Inner ineligible effect (backdrop_blur) fails closed identically to explicit retained layers.
    let mut bad = Runtime::new(
        AutoScrollState { backdrop_blur: true, ..AutoScrollState::new(300) },
        auto_scroll_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut bad);
    bad.wheel_event(
        WheelEvent::new(0.0, -8.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    let _ = bad.frame(1.0 / 120.0);
    assert!(
        !bad.core().has_active_retained_layers(),
        "ineligible inner backdrop_blur must fail closed on auto-armed scrollports",
    );
}

#[test]
fn programmatic_scroll_to_y_routes_end_to_end_via_pose_only_and_fails_closed_on_mutations_or_empty() {
    let _spatial = guard_spatial_nodes_for_test(false);
    let mut rt = Runtime::new(
        AutoScrollState::new(300),
        auto_scroll_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    settle_initial(&mut rt);
    assert!(!rt.core().paint.has_presenter());

    // Empty-jumps programmatic request (unknown key / glide-only) must never panic.
    {
        let (core, mut app) = rt.split_mut();
        core.scroll_to_offsets(&mut app, vec![ScrollRequest::to("missing-key", None, Some(10.0))]);
    }

    // First Tx::scroll_to_y lazily triggers auto-arm on the virtual scrollport.
    rt.update(|_, tx| {
        tx.live_only();
        tx.scroll_to_y("auto-scroller", 12.0);
    });
    let _ = rt.frame(0.0);
    assert!((scroll_y_of(&rt, "auto-scroller") - 12.0).abs() < 1e-5);
    assert!(rt.core().has_active_retained_layers());
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.wants_lazy_pose_arm()),
    );

    arm_bridge_direct(&mut rt, [260, 220]);
    let views0 = rt.state.views.get();

    // End-to-end live-only Tx::scroll_to_y + after_presented + wake_after(ZERO) routes through
    // try_route_pending_pose_scroll -> PoseOnly with 0 view rebuilds!
    rt.update(|_, tx| {
        tx.live_only();
        tx.scroll_to_y("auto-scroller", 28.0);
        tx.after_presented(|s: &mut AutoScrollState, outcome, _| s.outcomes.push(outcome));
        tx.wake_after(Duration::ZERO);
    });
    rt.core_mut().schedule_pending_wakes();
    let routed = {
        let (core, mut app) = rt.split_mut();
        core.try_route_pending_pose_scroll(&mut app)
    };
    assert!(routed, "pure in-certificate Tx::scroll_to_y must route without forcing Full frame");
    assert!((scroll_y_of(&rt, "auto-scroller") - 28.0).abs() < 1e-5);
    assert!(!rt.core().needs_commit(), "routed scroll must clear pending commit work");
    assert!(rt.core().can_pose_only_frame_ignoring_poll());
    let plan = rt
        .core_mut()
        .step_retained_pose_only([260, 220], 1, 1)
        .expect("in-certificate Tx::scroll_to_y must admit PoseOnly");
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_succeeded(plan.encoded_frame_id);
    assert_eq!(rt.state.views.get(), views0, "0 view rebuilds on in-certificate scroll_to_y");
    assert_eq!(rt.present_pose_telemetry().pose_only_frames, 1);

    // Same-frame state/view mutation alongside Tx::scroll_to_y MUST fail closed (never PoseOnly)!
    rt.update(|s, tx| {
        s.header_rev += 1;
        tx.scroll_to_y("auto-scroller", 36.0);
    });
    let routed_dirty = {
        let (core, mut app) = rt.split_mut();
        core.try_route_pending_pose_scroll(&mut app)
    };
    assert!(!routed_dirty, "view mutation alongside scroll_to_y must fail closed");
    let _ = rt.frame(0.0);
    assert!(rt.state.views.get() > views0, "mutated frame must run view rebuild");

    // Re-arm and verify out-of-certificate programmatic jump crosses overscan -> Reconcile + rearm.
    arm_bridge_direct(&mut rt, [260, 220]);
    {
        let (core, mut app) = rt.split_mut();
        core.scroll_to_offsets(&mut app, vec![ScrollRequest::to("auto-scroller", None, Some(2_400.0))]);
    }
    assert!(matches!(
        rt.present_pose_state(),
        PoseFastPathState::Reconcile {
            reason: PoseRejectReason::OutsidePaintedCoverage,
            ..
        }
    ));
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.wants_lazy_pose_arm()),
    );
}

#[test]
fn after_presented_delivers_on_window_drawable_and_headless_pose_completion_and_abort() {
    let _spatial = guard_spatial_nodes_for_test(false);
    let mut rt = Runtime::new(
        AutoScrollState::new(300),
        auto_scroll_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt);

    rt.wheel_event(
        WheelEvent::new(0.0, -8.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    let _ = rt.frame(1.0 / 120.0);
    arm_bridge_direct(&mut rt, [260, 220]);

    // 1. Windowed drawable confirmation path: pending after_presented must not veto PoseOnly.
    rt.update(|_, tx| {
        tx.live_only();
        tx.after_presented(|s: &mut AutoScrollState, outcome, _| s.outcomes.push(outcome));
    });
    assert!(rt.core().has_pending_after_presented());
    rt.wheel_event(
        WheelEvent::new(0.0, -6.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
    let plan = rt.core_mut().step_retained_pose_only([260, 220], 1, 1).expect("PoseOnly step");
    let drawable_seq = 77u64;
    if let Some(bridge) = rt.core_mut().paint.present.as_deref_mut() {
        bridge.note_pose_submit_succeeded(plan.encoded_frame_id);
        bridge.note_host_frame_encoded_for_id(plan.encoded_frame_id, Some(1), Some(drawable_seq), None);
    }
    let ids = rt.core_mut().take_after_presented();
    assert_eq!(ids.len(), 1);
    let mut tracker = AfterPresentedTracker::default();
    assert!(tracker.push(WaitKind::Drawable(drawable_seq), ids).is_empty());
    let ts = crate::time::now();
    let outcome = PresentedOutcome::Presented(Some(ts));
    let _ = rt.core_mut().paint.present.as_deref_mut().unwrap().apply_drawable_outcome(drawable_seq, outcome);
    let mut completed = Vec::new();
    tracker.complete_drawable(drawable_seq, outcome, &mut completed);
    for (id, o) in completed {
        rt.core_mut().answer_after_presented(id, o);
    }
    let _ = rt.frame(0.0);
    assert_eq!(rt.state.outcomes, vec![outcome]);

    // 2. Headless PoseOnly completion drains queued after_presented with Presented(None).
    arm_bridge_direct(&mut rt, [260, 220]);
    rt.update(|_, tx| {
        tx.live_only();
        tx.after_presented(|s: &mut AutoScrollState, outcome, _| s.outcomes.push(outcome));
    });
    rt.wheel_event(
        WheelEvent::new(0.0, -6.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    let _ = rt.present_step_pose_headless([260, 220]).expect("headless PoseOnly completion");
    assert!(!rt.core().has_pending_after_presented());
    let _ = rt.frame(0.0);
    assert_eq!(rt.state.outcomes.last(), Some(&PresentedOutcome::Presented(None)));

    // 3. Headless PoseOnly post-admission abort (mismatched target size) drains with Discarded.
    arm_bridge_direct(&mut rt, [260, 220]);
    rt.update(|_, tx| {
        tx.live_only();
        tx.after_presented(|s: &mut AutoScrollState, outcome, _| s.outcomes.push(outcome));
    });
    rt.wheel_event(
        WheelEvent::new(0.0, -6.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    assert!(rt.present_step_pose_headless([512, 512]).is_err());
    assert!(!rt.core().has_pending_after_presented());
    let _ = rt.frame(0.0);
    assert_eq!(rt.state.outcomes.last(), Some(&PresentedOutcome::Discarded));
}

#[test]
fn disjoint_offscreen_image_upload_preserves_pose_only_while_recreate_or_visible_rewrite_fails_closed() {
    let _spatial = guard_spatial_nodes_for_test(false);
    let visible_tile = Pixels::from_rgba_gpu_only(32, 32, [40, 120, 220, 255].repeat(32 * 32));
    let mut state = AutoScrollState::new(300);
    state.tile = Some(visible_tile.clone());
    let mut rt = Runtime::new(state, auto_scroll_view, (260.0, 220.0), Env::new(true, 1.0));
    rt.core_mut().images.set_backing(Backing::Gpu);
    settle_initial(&mut rt);
    drain_all_atlas_uploads(&mut rt);
    assert_eq!(rt.core().images.dirty_images(), DirtyImages::None);

    rt.wheel_event(
        WheelEvent::new(0.0, -8.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    let _ = rt.frame(1.0 / 120.0);
    drain_all_atlas_uploads(&mut rt);
    arm_bridge_direct(&mut rt, [260, 220]);

    rt.wheel_event(
        WheelEvent::new(0.0, -5.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));

    // 1. Disjoint offscreen shelf upload on page 0 (fresh virgin slot, page_writes_all_disjoint == true):
    //    must preserve PoseOnly!
    let offscreen_tile = Pixels::from_rgba_gpu_only(32, 32, [220, 90, 40, 255].repeat(32 * 32));
    let placed = rt
        .core_mut()
        .images
        .place(&offscreen_tile, [32.0, 32.0])
        .expect("place offscreen tile on same shelf page");
    assert_eq!(placed.page, 0);
    assert!(rt.core().images.page_writes_all_disjoint(0));
    assert!(matches!(rt.core().images.dirty_images(), DirtyImages::Rects(_)));
    assert!(rt.core().dirty_images_safe_for_pose_only());
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Ok(()),
        "disjoint offscreen shelf upload must preserve PoseOnly",
    );
    drain_all_atlas_uploads(&mut rt);

    // 2. Bound page texture growth/recreation (resized == true -> full-page DirtyAtlasRect) -> fail closed!
    let page_w = rt.core().images.pages[0].width;
    let page_h0 = rt.core().images.pages[0].height;
    let grow_tile = Pixels::from_rgba_gpu_only(
        page_w,
        256,
        [180, 180, 40, 255].repeat((page_w * 256) as usize),
    );
    let _ = rt
        .core_mut()
        .images
        .place(&grow_tile, [page_w as f32, 256.0])
        .expect("grow page 0 height");
    assert!(rt.core().images.pages[0].height > page_h0, "page 0 height must grow");
    assert!(matches!(rt.core().images.dirty_images(), DirtyImages::Rects(_)));
    assert!(!rt.core().dirty_images_safe_for_pose_only());
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::CompositorOrEffectPass),
    );
    drain_all_atlas_uploads(&mut rt);
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));

    // 3. Visible-slot in-place rewrite overlaps an armed instance's sampled slot -> fail closed!
    //    Run before `images.invalidate()` while `visible_tile` still holds a live shown generation.
    visible_tile.set_gpu_only(32, 32, [90, 230, 110, 255].repeat(32 * 32));
    assert!(rt.core_mut().images.try_refresh_shown_in_place().is_some());
    assert!(matches!(rt.core().images.dirty_images(), DirtyImages::Rects(_)));
    assert!(!rt.core().dirty_images_safe_for_pose_only());
    assert!(rt.core().can_pose_only_frame().is_err());
    let _ = rt.frame(1.0 / 120.0);
    drain_all_atlas_uploads(&mut rt);
    arm_bridge_direct(&mut rt, [260, 220]);
    rt.wheel_event(
        WheelEvent::new(0.0, -5.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));

    // 4. Whole-atlas invalidation (DirtyImages::Whole) -> fail closed!
    rt.core_mut().images.invalidate();
    assert_eq!(rt.core().images.dirty_images(), DirtyImages::Whole);
    assert!(!rt.core().dirty_images_safe_for_pose_only());
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::CompositorOrEffectPass),
    );
    drain_all_atlas_uploads(&mut rt);
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
}

#[test]
fn drawn_rects_and_viewport_scroll_sync_match_half_pixel_floor_rounding() {
    use crate::Live;
    use crate::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};

    struct HalfPxState {
        row_rect: Live<[f32; 4]>,
    }

    fn view(s: &HalfPxState, _: &mut Cx<HalfPxState>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(41)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 500.0),
            0.0,
        ));
        el().w_full().h_full().fill(WIN_BG).child(
            col()
                .key("half-px-scroll")
                .absolute(10.0, 12.0)
                .size(180.0, 140.0)
                .scroll(ScrollSpec::default())
                .child(
                    el().key("row-0")
                        .size(160.0, 30.0)
                        .fill(BAND_A)
                        .drawn_rect_into(&s.row_rect),
                )
                .child(el().size(160.0, 360.0).fill(BAND_B))
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(
        HalfPxState { row_rect: Live::new([0.0; 4]) },
        view,
        (220.0, 180.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let _ = rt.frame(1.0 / 60.0);
    let base_y = rt.state.row_rect.get()[1];

    // Settled -0.5 px translation in sync_captured_drawn_rects_for_frame rounds toward +infinity (0 px, not -1 px).
    let mut half_frame = (*rt.present_latest_frame().expect("initial frame")).clone();
    let layer0 = half_frame.layers.iter_mut().find(|l| l.id == RetainedLayerId(41)).expect("layer 41");
    layer0.has_active_motion = false;
    layer0.snapped_translation.y = -0.5;
    rt.core().sync_captured_drawn_rects_for_frame(&half_frame, None);
    assert!(
        (rt.state.row_rect.get()[1] - base_y).abs() <= 1e-4,
        "settled -0.5 px translation must round to 0 px, got {} vs base {base_y}",
        rt.state.row_rect.get()[1],
    );

    // Logical scroll offset 20.5 at 1.0x DPI captures base_scroll_offset.y == 20.0 and preserves
    // logical 20.5 in presenter after commit sync instead of snapping away to 21.0.
    rt.wheel_event(
        WheelEvent::new(0.0, -20.5)
            .at(80.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    for _ in 0..10 {
        let _ = rt.frame(1.0 / 60.0);
    }
    let content = rt.present_layer_content(RetainedLayerId(41)).expect("captured content");
    assert_eq!(content.base_scroll_offset.y, 20.0);
    let frame = rt.present_latest_frame().expect("scrolled frame");
    let sample = frame.layer(RetainedLayerId(41)).expect("scrolled sample");
    assert!((sample.scroll_offset.y - 20.5).abs() <= 1e-4);
    assert_eq!(sample.snapped_scroll_offset.y, 20.0);
    assert!((rt.state.row_rect.get()[1] - (base_y - 20.0)).abs() <= 1e-4);
}

#[test]
fn deferred_overscan_certifies_mounted_pose_only_and_fails_closed_at_mounted_boundary() {
    let _spatial = guard_spatial_nodes_for_test(false);
    use std::borrow::Cow;
    use crate::present::PoseRejectReason;
    use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, VirtualFill, col, el};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_overscan(2.0, 0.5)
                        .virtual_fill(VirtualFill::Lazy)
                        .virtual_rows(
                            200,
                            60.0,
                            |_: &(), i| Cow::Owned(format!("r-{i}")),
                            |_: &(), i| {
                                el().w_full().h(60.0).fill(if i % 2 == 0 {
                                    Color::srgb_u8(28, 32, 40)
                                } else {
                                    Color::srgb_u8(36, 42, 52)
                                })
                            },
                        ),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Scroll once to mount a partial budgeted window (`OverscanFill::Deferred`) and auto-arm pose.
    rt.update(|_, tx| tx.scroll_to_y("scroll", 120.0));
    rt.frame(1.0 / 60.0);
    let v = &rt.core().commit.virtuals["#0/scroll/rows"];
    assert!(v.has_deferred_overscan_fill(), "Lazy scroll must leave OverscanFill::Deferred");
    let mounted_end_y = v.pad_start_f64() + v.prefix(v.mounted_row_range().end);

    let _plan = rt
        .present_arm_pose_headless([320, 300])
        .expect("partial-overscan Deferred list must certify VirtualWindowCertificate");
    {
        let armed = rt.core().paint.present.as_deref().unwrap().armed_pose_layer().expect("armed");
        let cert = armed.virtual_window.as_ref().expect("virtual_window certificate");
        assert_eq!(cert.edge_pt, 0.0, "Deferred partial-overscan certificate must certify up to mounted bounds");
    }

    // Step inside mounted rows -> PoseOnly admitted.
    let inside_y = (mounted_end_y - 300.0 - 20.0).max(130.0) as f32;
    rt.update(|_, tx| { tx.live_only(); tx.scroll_to_y("scroll", inside_y); });
    let routed = { let (core, mut app) = rt.split_mut(); core.try_route_pending_pose_scroll(&mut app) };
    assert!(routed, "in-certificate scroll_to_y must route via PoseOnly");
    assert!(rt.present_step_pose_headless([320, 300]).is_ok());

    // Step past mounted rows -> fail-closed OutsidePaintedCoverage.
    let outside_y = (mounted_end_y + 120.0) as f32;
    let bridge = rt.core().paint.present.as_deref().unwrap();
    let armed_now = bridge.armed_pose_layer().expect("still armed");
    assert_eq!(
        rt.core()
            .verify_armed_virtual_window_live(armed_now, Some((0.0, f64::from(outside_y)))),
        Err(PoseRejectReason::OutsidePaintedCoverage),
    );
}

#[test]
fn large_step_outside_painted_coverage_does_not_lock_out_rearm() {
    let _spatial = guard_spatial_nodes_for_test(false);
    use crate::present::PresentBridge;
    use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_overscan(1.0, 0.25)
                        .virtual_rows(
                            400,
                            60.0,
                            |_: &(), i| std::borrow::Cow::Owned(format!("row-{i}")),
                            |_: &(), _| el().w_full().h(60.0).fill(Color::srgb_u8(40, 44, 52)),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 60.0) {}

    // Up to MAX_CONSECUTIVE_LARGE_STEP_EXEMPTIONS large jumps exceeding mounted half-span stay
    // exempt; further consecutive zero-yield large jumps resume normal lockout accounting.
    let mut y = 600.0_f32;
    rt.update(|_, tx| { tx.live_only(); tx.scroll_to_y("scroll", y); });
    rt.frame(1.0 / 60.0);
    for step in 0..=PresentBridge::MAX_CONSECUTIVE_LARGE_STEP_EXEMPTIONS {
        let _ = rt.present_arm_pose_headless([320, 300]).expect("re-arm after large jump");
        y += 600.0;
        rt.update(|_, tx| { tx.live_only(); tx.scroll_to_y("scroll", y); });
        rt.frame(1.0 / 60.0);
        let bridge = rt.core().paint.present.as_deref().unwrap();
        if step < PresentBridge::MAX_CONSECUTIVE_LARGE_STEP_EXEMPTIONS {
            assert_eq!(
                bridge.consecutive_zero_pose_arms(),
                0,
                "step {step}: bounded large-step exemption must not increment consecutive_zero_pose_arms"
            );
        } else {
            assert_eq!(
                bridge.consecutive_zero_pose_arms(),
                1,
                "step {step}: exhausting MAX_CONSECUTIVE_LARGE_STEP_EXEMPTIONS must resume zero-yield accounting"
            );
        }
    }
}

#[test]
fn armed_pose_admits_unchanged_after_presented_frames_without_disarming() {
    let _spatial = guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_overscan(2.0, 0.5)
                        .virtual_rows(
                            200,
                            60.0,
                            |_: &(), i| std::borrow::Cow::Owned(format!("row-{i}")),
                            |_: &(), _| el().w_full().h(60.0).fill(Color::srgb_u8(40, 44, 52)),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 60.0) {}
    // Initiate a scroll step so auto-pose captures the retained virtual scrollport, then arm before it settles stationary.
    rt.update(|_, tx| { tx.live_only(); tx.scroll_to_y("scroll", 10.0); });
    rt.frame(1.0 / 60.0);
    let _ = rt.present_arm_pose_headless([320, 300]).expect("arm pose");

    // Enqueue only an unchanged after_presented callback (HoldQuiet) with zero scroll delta:
    // can_pose_only_frame must stay Ok(()) instead of disarming into PaintKeep.
    rt.update(|_, tx| {
        tx.live_only();
        tx.after_presented(|_: &mut (), _, _| {});
    });
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
    let plan = rt.present_step_pose_headless([320, 300]).expect("quiet PoseOnly re-present");
    assert_eq!(plan.projection, [0.0, 0.0, 0.0, 0.0]);
    assert!(rt.core().paint.present.as_deref().and_then(crate::present::PresentBridge::armed_pose_layer).is_some());
}

#[test]
fn cpu_renderer_kind_blocks_auto_pose_activation_and_recovers_on_gpu_handover() {
    let _spatial = guard_spatial_nodes_for_test(false);
    let mut rt = Runtime::new(
        AutoScrollState::new(300),
        auto_scroll_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.set_renderer_kind(crate::RendererKind::Cpu);
    settle_initial(&mut rt);

    let vp_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("auto-scroller"))
        .expect("auto-scroller node");
    assert!(rt.core().has_continuous_pose_blocker());
    assert!(!rt.core().is_auto_pose_virtual_viewport(vp_idx));

    rt.wheel_event(WheelEvent::new(0.0, -8.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true));
    let _ = rt.frame(1.0 / 120.0);
    assert!(!rt.core().paint.has_presenter());
    assert!(!rt.core().tree.has_retained_layer && !rt.core().has_active_retained_layers());
    assert!(rt.core().auto_pose_viewport().is_none());

    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Ended).precise(true));
    rt.set_renderer_kind(crate::RendererKind::Gpu);
    let _ = rt.frame(0.2);
    assert!(!rt.core().has_continuous_pose_blocker());
    rt.wheel_event(WheelEvent::new(0.0, -8.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true));
    let _ = rt.frame(1.0 / 120.0);
    assert!(rt.core().tree.has_retained_layer && rt.core().has_active_retained_layers());
    assert!(rt.core().paint.present.as_deref().is_some_and(|b| b.wants_lazy_pose_arm()));

    rt.set_renderer_kind(crate::RendererKind::Cpu);
    let _ = rt.frame(1.0 / 120.0);
    assert!(!rt.core().tree.has_retained_layer && rt.core().auto_pose_viewport().is_none());
    assert!(!rt.core().paint.present.as_deref().is_some_and(|b| b.wants_lazy_pose_arm()));
}

#[test]
fn stationary_virtual_viewport_skips_auto_pose_during_commits_and_capture_blocks_auto_arm() {
    let _spatial = guard_spatial_nodes_for_test(false);
    fn view(s: &AutoScrollState, cx: &mut Cx<AutoScrollState>) -> El {
        auto_scroll_view(s, cx).child(
            el().key("drag-btn")
                .absolute(225.0, 20.0)
                .size(30.0, 30.0)
                .fill(BAND_A)
                .on_press(|_: &mut AutoScrollState| {}),
        )
    }

    let mut rt = Runtime::new(AutoScrollState::new(300), view, (260.0, 220.0), Env::new(true, 1.0));
    settle_initial(&mut rt);

    for _ in 0..4 {
        rt.update(|s, _| s.header_rev += 1);
        let _ = rt.frame(1.0 / 60.0);
        assert!(!rt.core().paint.has_presenter() && !rt.core().tree.has_retained_layer);
        assert!(rt.core().auto_pose_viewport().is_none());
    }

    rt.core_mut().pointer.drags_open = 1;
    assert!(rt.core().has_continuous_pose_blocker());
    rt.core_mut().pointer.drags_open = 0;

    rt.pointer_move(240.0, 35.0);
    rt.pointer_down(240.0, 35.0);
    assert!(rt.core().pointer.captured() && rt.core().has_continuous_pose_blocker());
    rt.wheel_event(WheelEvent::new(0.0, -8.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true));
    let _ = rt.frame(1.0 / 120.0);
    assert!(!rt.core().paint.has_presenter() && !rt.core().tree.has_retained_layer);
    assert!(rt.core().auto_pose_viewport().is_none() && !rt.core().has_active_retained_layers());

    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Ended).precise(true));
    rt.pointer_up(240.0, 35.0);
    let _ = rt.frame(0.2);
    assert!(!rt.core().pointer.captured() && !rt.core().has_continuous_pose_blocker());
    rt.wheel_event(WheelEvent::new(0.0, -8.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true));
    let _ = rt.frame(1.0 / 120.0);
    assert!(rt.core().tree.has_retained_layer && rt.core().has_active_retained_layers());
    assert!(rt.core().paint.present.as_deref().is_some_and(|b| b.wants_lazy_pose_arm()));
}

#[test]
fn try_slide_armed_visible_rows_handles_negative_or_nan_scroll_max_without_panicking() {
    use crate::present::{PopulatedRange, PresentBridge, RetainedLayerId, RetainedLayerSpec, ScrollConfig};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("obs-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                80,
                60.0,
                |_: &(), i| format!("r-{i}").into(),
                |_: &(), i| el().size(180.0, 60.0).fill(if i % 2 == 0 { BAND_A } else { BAND_B }),
            )
            .on_visible_rows(|_: &mut (), _| false);
        let spec = RetainedLayerSpec::new(RetainedLayerId(77))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full().h_full().fill(WIN_BG).child(
            col()
                .key("obs-scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new((), view, (240.0, 190.0), Env::new(true, 1.0));
    settle_initial(&mut rt);
    for _ in 0..24 {
        if rt.core().present_layer_content(RetainedLayerId(77)).is_some_and(|c| {
            c.virtual_window.as_ref().is_some_and(|w| w.has_visible_rows_observer && w.observed_visible_start == 0)
        }) { break; }
        let _ = rt.frame(1.0 / 60.0);
    }
    arm_bridge_direct(&mut rt, [240, 190]);
    let base_armed = rt.core().paint.present.as_deref().and_then(PresentBridge::armed_pose_layer).expect("armed").clone();
    let vw = base_armed.virtual_window.as_ref().expect("virtual_window");
    assert!(vw.has_visible_rows_observer && vw.observed_visible_start == 0 && vw.preserves_visible_range_at(vw.list_offset_at(0.0)));
    let valid_max = vw.scroll_max_y_pt;

    for (bad_max, bad_offset) in [
        (-5.0, 0.0),
        (-5.0, 80.0),
        (f64::NAN, 0.0),
        (f64::NEG_INFINITY, 0.0),
        (f64::INFINITY, f64::NAN),
        (valid_max, f64::NAN),
        (valid_max, f64::MAX),
    ] {
        let mut armed = base_armed.clone();
        armed.virtual_window.as_mut().unwrap().scroll_max_y_pt = bad_max;
        let _ = rt.core_mut().paint.present.as_deref_mut().unwrap().commit_armed_pose(armed);
        rt.core_mut().scroll.scrolls.get_mut(&base_armed.root_node).unwrap().offset = bad_offset;
        let res = rt.with_scoped_driver(|core, drv| core.try_slide_armed_visible_rows_for_pose(drv));
        assert!(matches!(res, Err((_, false))), "bad_max={bad_max}, bad_offset={bad_offset} must reject cleanly");
    }
}
