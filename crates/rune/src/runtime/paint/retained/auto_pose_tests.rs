//! Unit tests for lazy auto-armed `PoseOnly` scrollports, `after_presented` decoupling on
//! `PoseOnly` submits, in-certificate programmatic `Tx::scroll_to_y` routing, and disjoint
//! offscreen image shelf uploads vs fail-closed bound-page/visible-slot writes.

use std::cell::Cell;
use std::rc::Rc;

use crate::frame::after_presented::{AfterPresentedTracker, WaitKind};
use crate::pixels::{Backing, DirtyImages};
use crate::present::{PoseFastPathState, PoseRejectReason};
use crate::runtime::scroll::offset::ScrollRequest;
use crate::{
    Color, Cx, El, Env, GesturePhase, GrowthSpec, Pixels, PresentedOutcome, Runtime, ScrollSpec,
    SurfaceFit, TextStyle, WheelEvent, col, el, text,
};

const WIN_BG: Color = Color { r: 0.06, g: 0.08, b: 0.11, a: 1.0 };
const SCROLLER_BG: Color = Color { r: 0.12, g: 0.16, b: 0.23, a: 1.0 };
const BAND_A: Color = Color { r: 0.20, g: 0.34, b: 0.54, a: 1.0 };
const BAND_B: Color = Color { r: 0.25, g: 0.44, b: 0.36, a: 1.0 };

struct AutoScrollState {
    views: Rc<Cell<u64>>,
    rows: usize,
    backdrop_blur: bool,
    outcomes: Vec<PresentedOutcome>,
    tile: Option<Pixels>,
}

impl AutoScrollState {
    fn new(rows: usize) -> Self {
        Self {
            views: Rc::new(Cell::new(0)),
            rows,
            backdrop_blur: false,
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
    // Deliberately NO `.retained_layer(...)` — must stay passthrough while stationary and
    // lazily auto-arm on scroll!
    el().w_full().h_full().fill(WIN_BG).child(
        col()
            .key("auto-scroller")
            .absolute(20.0, 20.0)
            .size(200.0, 160.0)
            .fill(SCROLLER_BG)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list),
    )
}

fn settle_initial<S: 'static>(rt: &mut Runtime<S>) {
    let _ = rt.frame(0.0);
    for _ in 0..16 {
        if !rt.frame(1.0 / 120.0) {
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
fn scroll_virtual_rows_without_retained_layer_lazily_auto_arms_and_stays_passthrough_stationary() {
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
    assert!(bridge.contents[0].virtual_window.is_some(), "auto-armed layer must carry VirtualWindowCertificate");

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

    // 4. Inner ineligible effect (backdrop_blur) fails closed identically to explicit retained layers.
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
fn programmatic_scroll_to_y_routes_in_certificate_via_pose_only_and_fails_closed_outside_overscan() {
    let mut rt = Runtime::new(
        AutoScrollState::new(300),
        auto_scroll_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    settle_initial(&mut rt);
    assert!(!rt.core().paint.has_presenter());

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
        "programmatic scroll_to_y must request lazy auto-arm",
    );

    arm_bridge_direct(&mut rt, [260, 220]);
    let views0 = rt.state.views.get();

    // In-certificate programmatic scroll routes through PropertyUpdate::ScrollDelta -> PoseOnly!
    rt.with_driver(&mut |core, app| {
        core.scroll_to_offsets(app, vec![ScrollRequest::to("auto-scroller", None, Some(28.0))]);
    });
    assert!((scroll_y_of(&rt, "auto-scroller") - 28.0).abs() < 1e-5);
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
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

    // Out-of-certificate programmatic jump crosses overscan -> fails closed cleanly with rearm.
    rt.with_driver(&mut |core, app| {
        core.scroll_to_offsets(app, vec![ScrollRequest::to("auto-scroller", None, Some(2_400.0))]);
    });
    assert!(
        matches!(
            rt.present_pose_state(),
            PoseFastPathState::Reconcile {
                reason: PoseRejectReason::OutsidePaintedCoverage,
                ..
            }
        ),
        "out-of-certificate scroll_to_y must fail closed to Reconcile, got {:?}",
        rt.present_pose_state(),
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.wants_lazy_pose_arm()),
        "out-of-certificate scroll_to_y must preserve same-gesture rearm",
    );
}

#[test]
fn after_presented_does_not_veto_pose_only_and_delivers_on_drawable_confirmation() {
    let mut rt = Runtime::new(
        AutoScrollState::new(300),
        auto_scroll_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt);

    // Trigger lazy auto-arm via scroll and arm the bridge.
    rt.wheel_event(
        WheelEvent::new(0.0, -8.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    let _ = rt.frame(1.0 / 120.0);
    arm_bridge_direct(&mut rt, [260, 220]);

    // Queue a live-only Tx::after_presented callback alongside an in-certificate wheel scroll.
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
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Ok(()),
        "pending after_presented must not veto PoseOnly",
    );
    let plan = rt
        .core_mut()
        .step_retained_pose_only([260, 220], 1, 1)
        .expect("PoseOnly step succeeds with pending after_presented");
    let drawable_seq = 77u64;
    if let Some(bridge) = rt.core_mut().paint.present.as_deref_mut() {
        bridge.note_pose_submit_succeeded(plan.encoded_frame_id);
        bridge.note_host_frame_encoded_for_id(plan.encoded_frame_id, Some(1), Some(drawable_seq), None);
    }

    // Host settles the PoseOnly submit: claims after_presented IDs and confirms on drawable present.
    let ids = rt.core_mut().take_after_presented();
    assert_eq!(ids.len(), 1);
    assert!(!rt.core().has_pending_after_presented());
    let mut tracker = AfterPresentedTracker::default();
    assert!(tracker.push(WaitKind::Drawable(drawable_seq), ids).is_empty());

    let ts = crate::time::now();
    let outcome = PresentedOutcome::Presented(Some(ts));
    let _ = rt
        .core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .apply_drawable_outcome(drawable_seq, outcome);
    let mut completed = Vec::new();
    tracker.complete_drawable(drawable_seq, outcome, &mut completed);
    assert_eq!(completed.len(), 1);
    for (id, delivered_outcome) in completed {
        rt.core_mut().answer_after_presented(id, delivered_outcome);
    }
    let _ = rt.frame(0.0);
    assert_eq!(rt.state.outcomes, vec![outcome]);
}

#[test]
fn disjoint_offscreen_image_upload_preserves_pose_only_while_recreate_or_visible_rewrite_fails_closed() {
    let visible_tile = Pixels::from_rgba_gpu_only(32, 32, [40, 120, 220, 255].repeat(32 * 32));
    let mut state = AutoScrollState::new(300);
    state.tile = Some(visible_tile.clone());
    let mut rt = Runtime::new(state, auto_scroll_view, (260.0, 220.0), Env::new(true, 1.0));
    rt.core_mut().images.set_backing(Backing::Gpu);
    settle_initial(&mut rt);
    drain_all_atlas_uploads(&mut rt);
    assert_eq!(rt.core().images.dirty_images(), DirtyImages::None);

    // Lazily auto-arm on scroll and arm bridge with page 0 bound to `visible_tile`.
    rt.wheel_event(
        WheelEvent::new(0.0, -8.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    let _ = rt.frame(1.0 / 120.0);
    drain_all_atlas_uploads(&mut rt);
    arm_bridge_direct(&mut rt, [260, 220]);

    // Queue an in-certificate wheel step so PoseOnly is ready.
    rt.wheel_event(
        WheelEvent::new(0.0, -5.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));

    // 1. Disjoint offscreen shelf upload on page 0 (non-overlapping slot, no texture growth):
    //    must preserve PoseOnly!
    let offscreen_tile = Pixels::from_rgba_gpu_only(32, 32, [220, 90, 40, 255].repeat(32 * 32));
    let placed = rt
        .core_mut()
        .images
        .place(&offscreen_tile, [32.0, 32.0])
        .expect("place offscreen tile on same shelf page");
    assert_eq!(placed.page, 0);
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
        "bound page texture growth/recreation must fail closed out of PoseOnly",
    );
    drain_all_atlas_uploads(&mut rt);
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));

    // 3. Whole-atlas invalidation (DirtyImages::Whole) -> fail closed!
    rt.core_mut().images.invalidate();
    assert_eq!(rt.core().images.dirty_images(), DirtyImages::Whole);
    assert!(!rt.core().dirty_images_safe_for_pose_only());
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::CompositorOrEffectPass),
    );
    drain_all_atlas_uploads(&mut rt);
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));

    // 4. Visible-slot in-place rewrite overlaps an armed instance's sampled slot -> fail closed!
    visible_tile.set_gpu_only(32, 32, [90, 230, 110, 255].repeat(32 * 32));
    assert!(
        rt.core_mut().images.try_refresh_shown_in_place().is_some(),
        "visible tile refresh in place",
    );
    assert!(matches!(rt.core().images.dirty_images(), DirtyImages::Rects(_)));
    assert!(!rt.core().dirty_images_safe_for_pose_only());
    assert!(
        rt.core().can_pose_only_frame().is_err(),
        "visible-slot rewrite must fail closed out of PoseOnly",
    );
}
