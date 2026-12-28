//! Deterministic host-runnable unit tests for Linux [`NativeView`] lazy backing state machine,
//! X11 two-window geometry/SHAPE/hiding policy, Wayland hiding-over-misclipping policy, explicit
//! occupied bit, Z-order planning, and detach/reattach lifecycle.

use rune_motion::NodeId;

use crate::{Cx, El, Env, Key, KeyEvent, Mods, NativeView, Occluder, Runtime, col, el};

use super::super::NativeViewDraw;
use super::events::{MAX_QUEUED_EVENTS_PER_HOST, X11EventRouter, X11HostEventBatch, X11RoutedEvent};
use super::plan::{
    AttachAction, LinuxBackendKind, LinuxSlotMachine, LinuxSlotPhase, MAX_SHAPE_RECTS,
    WaylandAppliedState, WaylandHideReason, WaylandSlotPlan, X11Capabilities, X11HideReason,
    X11Rect, X11SlotDiff, X11SlotPlan, clip_and_inner_physical, has_intersecting_occluder,
    is_partially_clipped, plan_wayland_slot, plan_x11_slot, rounded_rect_bands,
    shown_matches_wayland_draws, shown_matches_x11_draws, subtract_occluders, x11_z_order_matches,
    x11_z_order_steps,
};

fn make_draw(
    slot: &NativeView,
    rect: [f32; 4],
    clip: Option<[f32; 4]>,
    radius: f32,
    inert: bool,
    occluders: Vec<Occluder>,
) -> NativeViewDraw {
    NativeViewDraw::from_parts(
        NodeId(1),
        slot.id(),
        rect,
        clip,
        radius,
        false,
        1.0,
        crate::NativeViewPlacement::Above,
        inert,
        true,
        occluders,
        slot.downgrade(),
        None,
    )
}

fn occ(rect: [f32; 4]) -> Occluder {
    Occluder::from_parts(rect, [0.0; 4], 1.0, None)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
}

#[test]
fn lazy_backing_lifecycle_x11_attach_hide_reshow_reparent_detach_and_reattach() {
    let mut sm = LinuxSlotMachine::new();
    assert_eq!(sm.phase(), LinuxSlotPhase::Unbacked);
    assert!(!sm.is_backed());
    assert!(!sm.in_window());
    assert!(!sm.is_mapped());
    assert_eq!(sm.backend_kind(), None);
    assert_eq!(sm.host_id(), None);
    assert!(sm.supports_tab_focus());
    assert!(!sm.has_subviews());
    assert!(!sm.takes_tab_focus());
    // Mapping while unbacked is a no-op.
    assert!(!sm.set_mapped(true));
    assert!(!sm.detach_from(1));

    // Lazy attach on first frame in X11 window 1.
    assert_eq!(sm.attach(LinuxBackendKind::X11, 1), AttachAction::Created);
    assert!(sm.is_backed());
    assert!(sm.in_window());
    assert!(!sm.is_mapped());
    assert_eq!(sm.backend_kind(), Some(LinuxBackendKind::X11));
    assert_eq!(sm.host_id(), Some(1));

    // Show -> hide -> reshow keeps `is_backed()` and `in_window()` true.
    assert!(sm.set_mapped(true));
    assert!(!sm.set_mapped(true));
    assert!(sm.is_mapped());
    assert!(sm.set_mapped(false));
    assert!(!sm.is_mapped());
    assert!(sm.is_backed());
    assert!(sm.in_window());
    assert!(sm.set_mapped(true));

    // Re-attaching to the same window reuses the container and preserves mapped state.
    assert_eq!(sm.attach(LinuxBackendKind::X11, 1), AttachAction::ReusedSameHost);
    assert!(sm.is_mapped());

    // Platform child detected on X11 enables `has_subviews()` and Tab participation.
    sm.set_platform_children(1);
    assert!(sm.has_subviews());
    assert!(sm.takes_tab_focus());

    // Reparenting to X11 window 2 preserves platform children and resets mapped until synced.
    assert_eq!(sm.attach(LinuxBackendKind::X11, 2), AttachAction::Reparented { from_host: 1 });
    assert_eq!(sm.host_id(), Some(2));
    assert!(!sm.is_mapped());
    assert!(sm.has_subviews());

    // Detaching from the old window 1 is ignored.
    assert!(!sm.detach_from(1));
    assert!(sm.is_backed());

    // Explicit occupied bit survives window close detach while platform children reset.
    sm.set_occupied(true);
    assert!(sm.detach_from(2));
    assert!(!sm.is_backed());
    assert!(!sm.in_window());
    assert!(!sm.is_mapped());
    assert_eq!(sm.backend_kind(), None);
    assert!(sm.is_occupied());
    assert!(sm.has_subviews());

    // Reattaching into a newly opened window 3 lazily backs fresh.
    assert_eq!(sm.attach(LinuxBackendKind::X11, 3), AttachAction::Created);
    assert!(sm.is_backed());
    assert!(sm.in_window());
    assert_eq!(sm.host_id(), Some(3));
    assert!(sm.detach_any());
    assert!(!sm.detach_any());
}

#[test]
fn lazy_backing_lifecycle_wayland_attach_recreate_and_documented_tab_opt_out() {
    let mut sm = LinuxSlotMachine::new();
    sm.set_occupied(true);
    assert!(sm.has_subviews());
    assert!(sm.takes_tab_focus(), "unbacked occupied slot remains eligible in headless tests");

    // Attaching to Wayland opts out of programmatic Tab entry while keeping `has_subviews()`.
    assert_eq!(sm.attach(LinuxBackendKind::Wayland, 10), AttachAction::Created);
    assert!(sm.is_backed());
    assert!(sm.in_window());
    assert!(!sm.supports_tab_focus());
    assert!(sm.has_subviews());
    assert!(!sm.takes_tab_focus());

    // Show then hide (e.g. occlusion/modal/partial clip): stays backed & in_window.
    assert!(sm.set_mapped(true));
    assert!(sm.is_mapped());
    assert!(sm.set_mapped(false));
    assert!(!sm.is_mapped());
    assert!(sm.is_backed());
    assert!(sm.in_window());

    // Moving to another Wayland window recreates rather than reparenting.
    assert_eq!(
        sm.attach(LinuxBackendKind::Wayland, 20),
        AttachAction::Recreated { from_kind: LinuxBackendKind::Wayland, from_host: 10 }
    );
    assert_eq!(sm.host_id(), Some(20));

    // Moving from Wayland to X11 recreates and restores programmatic Tab participation.
    assert_eq!(
        sm.attach(LinuxBackendKind::X11, 30),
        AttachAction::Recreated { from_kind: LinuxBackendKind::Wayland, from_host: 20 }
    );
    assert!(sm.supports_tab_focus());
    assert!(sm.takes_tab_focus());

    // Moving from X11 back to Wayland resets platform children and opts out of Tab again.
    sm.set_platform_children(2);
    sm.set_occupied(false);
    assert!(sm.has_subviews());
    assert_eq!(
        sm.attach(LinuxBackendKind::Wayland, 40),
        AttachAction::Recreated { from_kind: LinuxBackendKind::X11, from_host: 30 }
    );
    assert!(!sm.has_subviews());
    assert!(!sm.takes_tab_focus());
}

#[test]
fn explicit_occupied_bit_controls_has_subviews_and_tab_order() {
    struct State {
        slot: NativeView,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(200.0, 160.0)
            .child(el().key("before").role("button").label("Before").size(80.0, 24.0).focusable(true))
            .child(el().key("host").size(80.0, 40.0).native_view(&s.slot))
            .child(el().key("after").role("button").label("After").size(80.0, 24.0).focusable(true))
    }

    let slot = NativeView::new();
    assert!(!slot.is_occupied());
    assert!(!slot.has_subviews());

    let mut rt = Runtime::new(State { slot: slot.clone() }, view, (200.0, 160.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    // Unoccupied slot is skipped by Tab.
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // Setting explicit occupied bit marks `has_subviews()` and admits the slot into Tab order.
    slot.set_occupied(true);
    assert!(slot.is_occupied());
    assert!(slot.has_subviews());
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // Clearing occupied bit skips it again.
    slot.set_occupied(false);
    assert!(!slot.is_occupied());
    assert!(!slot.has_subviews());
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));
}

#[test]
fn x11_clip_and_inner_geometry_and_coordinate_clamping() {
    let (clip_r, inner_r) = clip_and_inner_physical([20.0, 30.0, 200.0, 120.0], None);
    assert_eq!(clip_r, X11Rect::new(20, 30, 200, 120));
    assert_eq!(inner_r, X11Rect::new(0, 0, 200, 120));

    // Top-clipped by 25px scroll: `clip_win` shrinks to 95px, `container_win` shifts -25px and
    // keeps full 120px height so child windows are clipped without being resized.
    let (clip_r, inner_r) =
        clip_and_inner_physical([10.0, -25.0, 200.0, 120.0], Some([10.0, 0.0, 200.0, 95.0]));
    assert_eq!(clip_r, X11Rect::new(10, 0, 200, 95));
    assert_eq!(inner_r, X11Rect::new(0, -25, 200, 120));

    // X11 geometry clamps zero sizes to 1 (avoiding X11 BadValue) and coordinates to i16 range.
    assert_eq!(X11Rect::new(-50_000, 50_000, 0, 100_000).to_create_geometry(), (i16::MIN, i16::MAX, 1, u16::MAX));
    assert_eq!(
        X11Rect::new(-50_000, 50_000, 0, 100_000).to_configure_geometry(),
        (i32::from(i16::MIN), i32::from(i16::MAX), 1, u32::from(u16::MAX))
    );

    // Non-finite inputs sanitize safely.
    let (nan_clip, nan_inner) = clip_and_inner_physical([f32::NAN, f32::INFINITY, 100.0, 50.0], None);
    assert_eq!(nan_clip, X11Rect::new(0, 0, 100, 50));
    assert_eq!(nan_inner, X11Rect::new(0, 0, 100, 50));
}

#[test]
fn x11_shape_capabilities_and_hiding_fallback_policy() {
    assert_eq!(X11Capabilities::from_shape_version(0, 0), X11Capabilities::NONE);
    assert_eq!(
        X11Capabilities::from_shape_version(1, 0),
        X11Capabilities { shape_bounding: true, shape_input: false }
    );
    assert_eq!(
        X11Capabilities::from_shape_version(1, 1),
        X11Capabilities { shape_bounding: true, shape_input: true }
    );
    assert_eq!(
        X11Capabilities::from_shape_version(2, 0),
        X11Capabilities { shape_bounding: true, shape_input: true }
    );

    let slot = NativeView::new();
    let full = X11Capabilities::from_shape_version(1, 1);
    let shape_10 = X11Capabilities::from_shape_version(1, 0);
    let none = X11Capabilities::NONE;

    // Empty draw collapses to Hidden(EmptyRect).
    let empty_draw = make_draw(&slot, [0.0, 0.0, 0.0, 40.0], None, 0.0, false, vec![]);
    assert_eq!(plan_x11_slot(&empty_draw, full), X11SlotPlan::Hidden(X11HideReason::EmptyRect));

    // Normal draw with radius and partial occluder under SHAPE 1.1: visible with both shapes.
    let draw = make_draw(
        &slot,
        [10.0, 20.0, 100.0, 80.0],
        None,
        12.0,
        false,
        vec![occ([40.0, 40.0, 30.0, 20.0])],
    );
    match plan_x11_slot(&draw, full) {
        X11SlotPlan::Visible(st) => {
            assert!(st.container_shape.is_some());
            assert!(st.clip_shape.is_some());
            assert!(st.hit_enabled);
        }
        other => panic!("expected Visible under SHAPE 1.1, got {other:?}"),
    }

    // Same occluded draw without SHAPE bounding -> MUST hide rather than misclipping above overlay.
    assert_eq!(plan_x11_slot(&draw, none), X11SlotPlan::Hidden(X11HideReason::OccludedWithoutShape));

    // Fully covered by occluder -> Hidden(FullyOccluded) even with SHAPE 1.1.
    let covered = make_draw(
        &slot,
        [10.0, 20.0, 100.0, 80.0],
        None,
        0.0,
        false,
        vec![occ([0.0, 0.0, 200.0, 200.0])],
    );
    assert_eq!(plan_x11_slot(&covered, full), X11SlotPlan::Hidden(X11HideReason::FullyOccluded));

    // Inert draw: visible with SHAPE 1.1 (empty SK::INPUT), hidden on SHAPE 1.0 or NONE so an
    // inert native view is never clickable.
    let inert_draw = make_draw(&slot, [10.0, 20.0, 100.0, 80.0], None, 0.0, true, vec![]);
    assert!(matches!(
        plan_x11_slot(&inert_draw, full),
        X11SlotPlan::Visible(st) if !st.hit_enabled
    ));
    assert_eq!(
        plan_x11_slot(&inert_draw, shape_10),
        X11SlotPlan::Hidden(X11HideReason::InertWithoutInputShape)
    );
    assert_eq!(
        plan_x11_slot(&inert_draw, none),
        X11SlotPlan::Hidden(X11HideReason::InertWithoutInputShape)
    );

    // Unoccluded, non-inert draw without SHAPE remains visible (rectangular).
    let plain = make_draw(&slot, [10.0, 20.0, 100.0, 80.0], None, 8.0, false, vec![]);
    match plan_x11_slot(&plain, none) {
        X11SlotPlan::Visible(st) => {
            assert_eq!(st.container_shape, None);
            assert_eq!(st.clip_shape, None);
        }
        other => panic!("expected Visible plain draw without SHAPE, got {other:?}"),
    }
}

#[test]
fn x11_rounded_bands_and_occluder_subtraction_preserve_disjoint_area() {
    assert_eq!(rounded_rect_bands(100, 80, 0.0), None);
    assert_eq!(rounded_rect_bands(100, 80, 0.4), None);
    assert_eq!(rounded_rect_bands(100, 80, f32::NAN), None);
    assert_eq!(rounded_rect_bands(0, 80, 10.0), None);

    let bands = rounded_rect_bands(100, 60, 12.0).expect("rounded bands");
    // Must span every row from 0..60 without gaps or overlaps and trim top/bottom corners.
    assert!(bands.len() >= 3);
    assert!(bands[0].x > 0, "top corner row should be inset");
    assert_eq!(bands.first().unwrap().y, 0);
    let last = bands.last().unwrap();
    assert_eq!(i32::from(last.y) + i32::from(last.h), 60);
    assert_eq!(bands[0].x, last.x, "top and bottom corner rows must be symmetric");
    for pair in bands.windows(2) {
        assert_eq!(i32::from(pair[0].y) + i32::from(pair[0].h), i32::from(pair[1].y));
        assert!(i32::from(pair[0].x) + i32::from(pair[0].w) <= 100);
    }

    // Non-intersecting occluder returns None.
    let clip = X11Rect::new(10, 20, 100, 80);
    assert_eq!(subtract_occluders(clip, &[occ([200.0, 200.0, 40.0, 40.0])]), None);

    // Centered 20x20 hole inside 100x80 leaves 4 disjoint strips with exact area 8000 - 400 = 7600.
    let vis = subtract_occluders(clip, &[occ([50.0, 50.0, 20.0, 20.0])]).expect("cutout");
    assert_eq!(vis.len(), 4);
    let area: i64 = vis.iter().map(|r| i64::from(r.w) * i64::from(r.h)).sum();
    assert_eq!(area, 100 * 80 - 20 * 20);

    // Pathological overlapping checkerboard exceeding MAX_SHAPE_RECTS safely collapses to empty
    // (hiding the slot instead of unbounded allocation or misclipping).
    let mut many = Vec::new();
    for i in 0..(MAX_SHAPE_RECTS / 2) {
        let x = 10.0 + ((i * 3) % 90) as f32;
        let y = 20.0 + ((i * 5) % 70) as f32;
        many.push(occ([x, y, 2.0, 2.0]));
    }
    let bounded = subtract_occluders(clip, &many).expect("cutouts");
    assert!(bounded.len() <= MAX_SHAPE_RECTS);
}

#[test]
fn x11_slot_diff_shown_matching_and_z_order_planning() {
    let a = NativeView::new();
    let b = NativeView::new();
    let caps = X11Capabilities::from_shape_version(1, 1);

    let d1 = make_draw(&a, [0.0, 0.0, 100.0, 80.0], None, 0.0, false, vec![]);
    let d2 = make_draw(&a, [0.0, 0.0, 100.0, 80.0], None, 0.0, true, vec![]);
    let X11SlotPlan::Visible(s1) = plan_x11_slot(&d1, caps) else { unreachable!() };
    let X11SlotPlan::Visible(s2) = plan_x11_slot(&d2, caps) else { unreachable!() };

    let first = X11SlotDiff::compute(None, &s1);
    assert!(first.newly_shown && first.clip_changed && first.inner_changed && !first.went_inert);

    let same = X11SlotDiff::compute(Some(&s1), &s1);
    assert!(!same.newly_shown && !same.clip_changed && !same.inner_changed && !same.hit_changed);

    let inert_diff = X11SlotDiff::compute(Some(&s1), &s2);
    assert!(inert_diff.hit_changed && inert_diff.went_inert && !inert_diff.clip_changed);

    // Duplicate slot in one frame: last draw wins in `shown_matches_x11_draws`.
    let db = make_draw(&b, [20.0, 20.0, 60.0, 40.0], None, 0.0, false, vec![]);
    let X11SlotPlan::Visible(sb) = plan_x11_slot(&db, caps) else { unreachable!() };
    let draws = vec![d1.clone(), db.clone(), d2.clone()];
    assert!(shown_matches_x11_draws(&[sb.clone(), s2.clone()], &draws, caps));
    assert!(!shown_matches_x11_draws(&[s1, sb], &draws, caps));

    // Z-order helpers.
    assert!(x11_z_order_matches(&[10, 1, 20, 2, 3], &[1, 2, 3]));
    assert!(!x11_z_order_matches(&[1, 3, 2], &[1, 2, 3]));
    assert_eq!(x11_z_order_steps(&[1, 2, 3]), vec![(2, 1), (3, 2)]);
}

#[test]
fn wayland_hides_on_partial_clip_or_occluder_and_positions_logical_coords() {
    let slot = NativeView::new();

    // Unclipped, unoccluded at 2x scale -> Visible at logical coordinates.
    let clean = make_draw(&slot, [24.0, 48.0, 320.0, 160.0], None, 12.0, false, vec![]);
    assert_eq!(
        plan_wayland_slot(&clean, 2.0),
        WaylandSlotPlan::Visible(WaylandAppliedState {
            view_id: slot.id(),
            x: 12,
            y: 24,
            w: 160,
            h: 80,
            hit_enabled: true,
            input_clip: None,
            under: false,
        })
    );

    // `El::inert` stays visible with `hit_enabled: false` (empty `wl_region`).
    let inert = make_draw(&slot, [24.0, 48.0, 320.0, 160.0], None, 0.0, true, vec![]);
    assert_eq!(
        plan_wayland_slot(&inert, 2.0),
        WaylandSlotPlan::Visible(WaylandAppliedState {
            view_id: slot.id(),
            x: 12,
            y: 24,
            w: 160,
            h: 80,
            hit_enabled: false,
            input_clip: None,
            under: false,
        })
    );

    // Sub-half-pixel clip noise does NOT falsely hide.
    assert!(!is_partially_clipped([10.0, 10.0, 100.0, 80.0], Some([10.2, 10.0, 99.6, 80.0])));

    // Partial clip on any edge -> Hidden(PartiallyClipped) rather than misclipping.
    for clipped_rect in [
        [26.0, 48.0, 318.0, 160.0], // left
        [24.0, 50.0, 320.0, 158.0], // top
        [24.0, 48.0, 310.0, 160.0], // right
        [24.0, 48.0, 320.0, 150.0], // bottom
    ] {
        let d = make_draw(&slot, [24.0, 48.0, 320.0, 160.0], Some(clipped_rect), 0.0, false, vec![]);
        assert_eq!(
            plan_wayland_slot(&d, 2.0),
            WaylandSlotPlan::Hidden(WaylandHideReason::PartiallyClipped)
        );
    }

    // Non-modal occluder intersecting a second distinct slot -> Hidden(Occluded).
    let occluded_slot = NativeView::new();
    let occluded = make_draw(
        &occluded_slot,
        [24.0, 48.0, 320.0, 160.0],
        None,
        0.0,
        false,
        vec![occ([340.0, 200.0, 40.0, 40.0])],
    );
    assert!(has_intersecting_occluder(occluded.rect, &occluded.occluders));
    assert_eq!(plan_wayland_slot(&occluded, 2.0), WaylandSlotPlan::Hidden(WaylandHideReason::Occluded));

    // Disjoint occluder does NOT hide the view.
    let disjoint = make_draw(
        &slot,
        [24.0, 48.0, 320.0, 160.0],
        None,
        0.0,
        false,
        vec![occ([400.0, 400.0, 40.0, 40.0])],
    );
    assert!(!has_intersecting_occluder(disjoint.rect, &disjoint.occluders));
    assert!(matches!(plan_wayland_slot(&disjoint, 2.0), WaylandSlotPlan::Visible(_)));

    // Zero-sized or non-finite rect -> Hidden(EmptyRect).
    let empty = make_draw(&slot, [0.0, 0.0, 0.0, 40.0], None, 0.0, false, vec![]);
    assert_eq!(plan_wayland_slot(&empty, 1.0), WaylandSlotPlan::Hidden(WaylandHideReason::EmptyRect));

    // `shown_matches_wayland_draws` skips hidden entries and checks visible entries in order.
    let WaylandSlotPlan::Visible(vis_state) = plan_wayland_slot(&clean, 2.0) else { unreachable!() };
    assert!(shown_matches_wayland_draws(&[vis_state], &[clean.clone(), occluded.clone()], 2.0));
    assert!(!shown_matches_wayland_draws(&[vis_state], &[inert], 2.0));
}

#[test]
fn wayland_self_clipped_keeps_partial_clip_visible_and_clips_input_region() {
    let slot = NativeView::new();
    let was_backed = slot.is_backed();
    #[cfg(target_os = "linux")]
    assert!(!was_backed, "Linux NativeView backing is lazy until attached to a window");
    assert!(!slot.is_self_clipped());
    slot.set_self_clipped(true);
    assert!(slot.is_self_clipped());
    assert_eq!(slot.is_backed(), was_backed, "set_self_clipped must not fabricate a backing handle");

    // Partial clip on top/left/right/bottom at 2x scale stays mapped at the visible clip origin
    // with a matching surface-local input region `(0, 0, w, h)`.
    for (clip_px, expected) in [
        ([26.0, 48.0, 318.0, 160.0], (13, 24, 159, 80)), // left
        ([24.0, 128.0, 320.0, 80.0], (12, 64, 160, 40)), // top (half scrolled off)
        ([24.0, 48.0, 200.0, 160.0], (12, 24, 100, 80)), // right
        ([24.0, 48.0, 320.0, 90.0], (12, 24, 160, 45)),  // bottom
        ([0.0, 100.0, 400.0, 200.0], (12, 50, 160, 54)), // intersected against rect
    ] {
        let d = make_draw(&slot, [24.0, 48.0, 320.0, 160.0], Some(clip_px), 0.0, false, vec![]);
        let (x, y, w, h) = expected;
        assert_eq!(
            plan_wayland_slot(&d, 2.0),
            WaylandSlotPlan::Visible(WaylandAppliedState {
                view_id: slot.id(),
                x,
                y,
                w,
                h,
                hit_enabled: true,
                input_clip: Some((w, h)),
                under: false,
            })
        );
    }

    // Unclipped self-clipped slot keeps `input_clip: None` (full surface).
    let unclipped = make_draw(&slot, [24.0, 48.0, 320.0, 160.0], None, 0.0, false, vec![]);
    assert_eq!(
        plan_wayland_slot(&unclipped, 2.0),
        WaylandSlotPlan::Visible(WaylandAppliedState {
            view_id: slot.id(),
            x: 12,
            y: 24,
            w: 160,
            h: 80,
            hit_enabled: true,
            input_clip: None,
            under: false,
        })
    );

    // `El::inert` still disables hit-testing while partially clipped.
    let inert = make_draw(&slot, [24.0, 48.0, 320.0, 160.0], Some([24.0, 128.0, 320.0, 80.0]), 0.0, true, vec![]);
    assert_eq!(
        plan_wayland_slot(&inert, 2.0),
        WaylandSlotPlan::Visible(WaylandAppliedState {
            view_id: slot.id(),
            x: 12,
            y: 64,
            w: 160,
            h: 40,
            hit_enabled: false,
            input_clip: Some((160, 40)),
            under: false,
        })
    );

    // An occluder overlapping only the clipped-away top half does not hide the visible bottom half.
    let occ_clipped_away = make_draw(
        &slot,
        [24.0, 48.0, 320.0, 160.0],
        Some([24.0, 128.0, 320.0, 80.0]),
        0.0,
        false,
        vec![occ([24.0, 48.0, 100.0, 60.0])],
    );
    assert!(matches!(plan_wayland_slot(&occ_clipped_away, 2.0), WaylandSlotPlan::Visible(_)));

    // An occluder overlapping the visible portion still hides until the overlay closes.
    let occ_visible = make_draw(
        &slot,
        [24.0, 48.0, 320.0, 160.0],
        Some([24.0, 128.0, 320.0, 80.0]),
        0.0,
        false,
        vec![occ([40.0, 140.0, 40.0, 40.0])],
    );
    assert_eq!(plan_wayland_slot(&occ_visible, 2.0), WaylandSlotPlan::Hidden(WaylandHideReason::Occluded));

    // Zero-area, disjoint, or non-finite clips collapse to `EmptyRect`.
    for bad in [[24.0, 48.0, 0.0, 80.0], [500.0, 48.0, 40.0, 80.0], [f32::NAN, 48.0, 40.0, 80.0]] {
        let d = make_draw(&slot, [24.0, 48.0, 320.0, 160.0], Some(bad), 0.0, false, vec![]);
        assert_eq!(plan_wayland_slot(&d, 2.0), WaylandSlotPlan::Hidden(WaylandHideReason::EmptyRect));
    }

    // Opting back out invalidates `shown_matches_wayland_draws` and hides on partial clip again.
    let half = make_draw(&slot, [24.0, 48.0, 320.0, 160.0], Some([24.0, 128.0, 320.0, 80.0]), 0.0, false, vec![]);
    let WaylandSlotPlan::Visible(half_state) = plan_wayland_slot(&half, 2.0) else { unreachable!() };
    assert!(shown_matches_wayland_draws(&[half_state], &[half.clone()], 2.0));
    slot.set_self_clipped(false);
    assert!(!slot.is_self_clipped());
    assert!(!shown_matches_wayland_draws(&[half_state], &[half.clone()], 2.0));
    assert_eq!(plan_wayland_slot(&half, 2.0), WaylandSlotPlan::Hidden(WaylandHideReason::PartiallyClipped));
}

#[test]
fn x11_event_router_preserves_sibling_host_events_across_shared_connection() {
    let mut router = X11EventRouter::default();
    let host_a = 0x100u64;
    let host_b = 0x200u64;
    router.register_slot(host_a, 10, 11);
    router.register_slot(host_b, 20, 21);

    // Host A drains a mixed batch containing notifications for both Host A and Host B.
    router.route(X11RoutedEvent::ChildAttached { container_win: 21, child_win: 201 });
    router.route(X11RoutedEvent::ChildAttached { container_win: 11, child_win: 101 });
    router.route(X11RoutedEvent::ClipDestroyed { clip_win: 20 });
    router.route(X11RoutedEvent::ChildAttached { container_win: 999, child_win: 901 });

    // Taking Host A's events returns only Host A's notification and keeps Host B's intact.
    assert_eq!(
        router.take_for_host(host_a),
        X11HostEventBatch {
            events: vec![X11RoutedEvent::ChildAttached { container_win: 11, child_win: 101 }],
            needs_reconcile: false,
        },
    );
    assert_eq!(router.take_for_host(host_a), X11HostEventBatch::default());

    // Host B subsequently receives both its child-attach and external-destroy notifications in FIFO order.
    assert_eq!(
        router.take_for_host(host_b),
        X11HostEventBatch {
            events: vec![
                X11RoutedEvent::ChildAttached { container_win: 21, child_win: 201 },
                X11RoutedEvent::ClipDestroyed { clip_win: 20 },
            ],
            needs_reconcile: false,
        },
    );

    // Reparenting slot (10, 11) from Host A to Host B updates routing cleanly.
    router.register_slot(host_b, 10, 11);
    router.route(X11RoutedEvent::ChildAttached { container_win: 11, child_win: 102 });
    assert_eq!(router.take_for_host(host_a), X11HostEventBatch::default());
    assert_eq!(
        router.take_for_host(host_b),
        X11HostEventBatch {
            events: vec![X11RoutedEvent::ChildAttached { container_win: 11, child_win: 102 }],
            needs_reconcile: false,
        },
    );

    // Overflow sets `needs_reconcile` AND never drops `ClipDestroyed` notifications.
    router.register_slot(host_a, 30, 31);
    router.register_slot(host_a, 40, 41);
    for i in 0..(MAX_QUEUED_EVENTS_PER_HOST + 20) {
        router.route(X11RoutedEvent::ChildAttached { container_win: 31, child_win: 1000 + i as u32 });
    }
    router.route(X11RoutedEvent::ClipDestroyed { clip_win: 30 });
    router.route(X11RoutedEvent::ClipDestroyed { clip_win: 40 });
    router.route(X11RoutedEvent::ClipDestroyed { clip_win: 10 });

    let batch_a = router.take_for_host(host_a);
    assert!(batch_a.needs_reconcile, "overflow must trigger full host reconciliation");
    assert_eq!(batch_a.events.len(), MAX_QUEUED_EVENTS_PER_HOST);
    assert!(
        batch_a.events.contains(&X11RoutedEvent::ClipDestroyed { clip_win: 30 })
            && batch_a.events.contains(&X11RoutedEvent::ClipDestroyed { clip_win: 40 }),
        "overflow must never drop ClipDestroyed notifications",
    );
    assert_eq!(router.take_for_host(host_a), X11HostEventBatch::default());

    // Sibling Host B is unaffected by Host A's overflow.
    assert_eq!(
        router.take_for_host(host_b),
        X11HostEventBatch {
            events: vec![X11RoutedEvent::ClipDestroyed { clip_win: 10 }],
            needs_reconcile: false,
        },
    );

    // Closing Host A clears only Host A's registrations and buffered queue.
    router.route(X11RoutedEvent::ChildAttached { container_win: 31, child_win: 3001 });
    router.route(X11RoutedEvent::ChildAttached { container_win: 11, child_win: 2001 });
    router.unregister_host(host_a);
    assert_eq!(router.take_for_host(host_a), X11HostEventBatch::default());
    assert_eq!(
        router.take_for_host(host_b),
        X11HostEventBatch {
            events: vec![X11RoutedEvent::ChildAttached { container_win: 11, child_win: 2001 }],
            needs_reconcile: false,
        },
    );
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn linux_native_view_starts_supported_but_unbacked_until_attached_to_window() {
    use winit::raw_window_handle::{HandleError, HasDisplayHandle, HasWindowHandle};

    assert!(NativeView::is_supported());
    let slot = NativeView::new();
    assert!(!slot.is_backed(), "Linux NativeView uses lazy backing until attached to a live window");
    assert!(!slot.in_window());
    assert!(!slot.has_subviews());
    assert!(matches!(slot.window_handle(), Err(HandleError::Unavailable)));
    assert!(matches!(slot.display_handle(), Err(HandleError::Unavailable)));

    slot.set_occupied(true);
    assert!(slot.is_occupied());
    assert!(slot.has_subviews());
    assert!(!slot.is_backed(), "set_occupied must not fabricate a backing handle");
}

#[test]
fn x11_rounded_ancestor_clip_trims_corners_intersects_occluders_and_clears() {
    use crate::NativeViewRoundedClip;

    let slot = NativeView::new();
    let full = X11Capabilities::from_shape_version(1, 1);
    let none = X11Capabilities::NONE;
    let card = NativeViewRoundedClip { rect: [0.0, 0.0, 200.0, 200.0], radii: [12.0; 4] };
    // Bottom-flush view [0, 40, 200, 160]: top remains full width, bottom corners are trimmed.
    let draw = make_draw(&slot, [0.0, 40.0, 200.0, 160.0], None, 0.0, false, Vec::new())
        .with_rounded_clip(Some(card));
    let X11SlotPlan::Visible(st) = plan_x11_slot(&draw, full) else {
        panic!("expected visible X11 slot");
    };
    let bands = st.clip_shape.as_deref().expect("rounded clip bands");
    assert_eq!(bands[0].x, 0);
    assert_eq!(bands[0].y, 0);
    assert_eq!(bands[0].w, 200);
    assert!(bands[0].h >= 148, "upper rows clear of bottom corners stay full width: {:?}", bands[0]);
    let last = bands.last().unwrap();
    assert_eq!(i32::from(last.y) + i32::from(last.h), 160);
    assert!(last.x > 0 && last.w < 200, "bottom corner row must be inset: {last:?}");
    assert!(!X11SlotDiff::compute(Some(&st), &st).clip_shape_changed);

    // Without SHAPE bounding, unoccluded slot stays visible as rectangular (no clip_shape).
    let X11SlotPlan::Visible(no_shape) = plan_x11_slot(&draw, none) else {
        panic!("expected visible without SHAPE");
    };
    assert_eq!(no_shape.clip_shape, None);

    // Intersects with an occluder cutout without leaving occluded pixels inside any band.
    let occ_draw = make_draw(&slot, [0.0, 40.0, 200.0, 160.0], None, 0.0, false, vec![occ([50.0, 60.0, 40.0, 40.0])])
        .with_rounded_clip(Some(card));
    let X11SlotPlan::Visible(occ_st) = plan_x11_slot(&occ_draw, full) else {
        panic!("expected visible occluded slot");
    };
    let occ_rects = occ_st.clip_shape.as_deref().expect("intersected rects");
    assert!(!occ_rects.is_empty());
    assert!(occ_rects.iter().all(|r| !(r.x <= 60 && i32::from(r.x) + i32::from(r.w) > 60 && r.y <= 30 && i32::from(r.y) + i32::from(r.h) > 30)));

    // Clearing rounded_clip resets clip_shape back to None.
    let plain = make_draw(&slot, [0.0, 40.0, 200.0, 160.0], None, 0.0, false, Vec::new());
    let X11SlotPlan::Visible(cleared) = plan_x11_slot(&plain, full) else {
        panic!("expected visible cleared slot");
    };
    assert_eq!(cleared.clip_shape, None);
    assert!(X11SlotDiff::compute(Some(&st), &cleared).clip_shape_changed);
}

#[test]
fn x11_rounded_clip_enforces_strict_yx_banding_and_clamps_above_i16_max() {
    use crate::NativeViewRoundedClip;
    use super::plan::X11ShapeRect;
    use super::rounded_clip::apply_x11_rounded_clip;

    let assert_strict_yx_banded = |rects: &[X11ShapeRect]| {
        let max = i32::from(i16::MAX);
        for &r in rects {
            assert!(r.w > 0 && r.h > 0, "empty rect in YX-banded output: {r:?}");
            assert!(r.x >= 0 && r.y >= 0, "negative origin in output: {r:?}");
            assert!(i32::from(r.x) + i32::from(r.w) <= max, "x2 exceeds i16::MAX: {r:?}");
            assert!(i32::from(r.y) + i32::from(r.h) <= max, "y2 exceeds i16::MAX: {r:?}");
        }
        let mut i = 0;
        let mut prev_y_end: Option<i32> = None;
        let mut prev_spans: Vec<(i32, i32)> = Vec::new();
        while i < rects.len() {
            let y0 = i32::from(rects[i].y);
            let h = i32::from(rects[i].h);
            let y1 = y0 + h;
            if let Some(py1) = prev_y_end {
                assert!(y0 >= py1, "bands overlap or are out of order: prev_y1={py1}, y0={y0}");
            }
            let mut spans = Vec::new();
            let mut prev_x_end: Option<i32> = None;
            while i < rects.len() && i32::from(rects[i].y) == y0 {
                let r = rects[i];
                assert_eq!(i32::from(r.h), h, "mixed heights inside band y={y0}: {r:?}");
                let x0 = i32::from(r.x);
                let x1 = x0 + i32::from(r.w);
                if let Some(px1) = prev_x_end {
                    assert!(x0 > px1, "overlapping or unmerged spans in band y={y0}: {px1} vs {x0}");
                }
                spans.push((x0, x1));
                prev_x_end = Some(x1);
                i += 1;
            }
            if prev_y_end == Some(y0) {
                assert_ne!(spans, prev_spans, "abutting identical bands at y={y0} were not merged");
            }
            prev_y_end = Some(y1);
            prev_spans = spans;
        }
    };

    // Unsorted, overlapping, staggered base rects intersected with rounded clip produce exact
    // strict YX-banded output.
    let card = NativeViewRoundedClip { rect: [0.0, 0.0, 40.0, 40.0], radii: [8.0; 4] };
    let clip = X11Rect::new(0, 0, 40, 40);
    let raw_base = vec![
        X11ShapeRect::new(20, 10, 20, 30),
        X11ShapeRect::new(0, 0, 25, 25),
        X11ShapeRect::new(25, 10, 15, 15),
    ];
    let banded = apply_x11_rounded_clip(clip, Some(card), Some(raw_base.clone())).unwrap();
    assert_strict_yx_banded(&banded);
    let expected_mask = apply_x11_rounded_clip(clip, Some(card), None).unwrap();
    assert_strict_yx_banded(&expected_mask);
    let contains = |rs: &[X11ShapeRect], x: i32, y: i32| {
        rs.iter().any(|r| {
            let (rx, ry) = (i32::from(r.x), i32::from(r.y));
            x >= rx && x < rx + i32::from(r.w) && y >= ry && y < ry + i32::from(r.h)
        })
    };
    for y in 0..40 {
        for x in 0..40 {
            let want = contains(&raw_base, x, y) && contains(&expected_mask, x, y);
            assert_eq!(contains(&banded, x, y), want, "coverage mismatch at ({x}, {y})");
        }
    }

    // Two staggered occluders through `plan_x11_slot` stay strictly YX-banded.
    let slot = NativeView::new();
    let full = X11Capabilities::from_shape_version(1, 1);
    let big_card = NativeViewRoundedClip { rect: [0.0, 0.0, 200.0, 200.0], radii: [12.0; 4] };
    let draw = make_draw(
        &slot,
        [0.0, 0.0, 200.0, 200.0],
        None,
        0.0,
        false,
        vec![occ([20.0, 30.0, 60.0, 50.0]), occ([100.0, 50.0, 60.0, 60.0])],
    )
    .with_rounded_clip(Some(big_card));
    let X11SlotPlan::Visible(st) = plan_x11_slot(&draw, full) else {
        panic!("expected visible slot");
    };
    assert_strict_yx_banded(st.clip_shape.as_deref().expect("clip shape"));

    // Coordinates above `i16::MAX` (32_767) are clipped cleanly before conversion without overlaps.
    let huge = X11Rect::new(0, 0, 40_000, 40_000);
    let huge_card = NativeViewRoundedClip { rect: [0.0, 0.0, 40_000.0, 40_000.0], radii: [12.0; 4] };
    let huge_none = apply_x11_rounded_clip(huge, Some(huge_card), None).unwrap();
    assert!(!huge_none.is_empty());
    assert_strict_yx_banded(&huge_none);

    let edge_base = vec![
        X11ShapeRect::new(32_760, 0, 100, 100),
        X11ShapeRect::new(32_767, 0, 50, 100),
        X11ShapeRect::new(0, 32_767, 100, 50),
    ];
    let huge_base = apply_x11_rounded_clip(huge, Some(huge_card), Some(edge_base)).unwrap();
    assert!(!huge_base.is_empty());
    assert_strict_yx_banded(&huge_base);

    // A rounded clip starting entirely past `i16::MAX` is discarded instead of clamped onto 32_767.
    let past = NativeViewRoundedClip { rect: [33_000.0, 0.0, 200.0, 200.0], radii: [12.0; 4] };
    assert_eq!(apply_x11_rounded_clip(huge, Some(past), None).as_deref(), Some(&[][..]));

    // When only right corners past `i16::MAX` are rounded, clamping collapses bands into one rect.
    let right_only = NativeViewRoundedClip {
        rect: [0.0, 0.0, 40_000.0, 200.0],
        radii: [0.0, 12.0, 12.0, 0.0],
    };
    let collapsed = apply_x11_rounded_clip(X11Rect::new(0, 0, 40_000, 200), Some(right_only), None)
        .unwrap();
    assert_eq!(collapsed, vec![X11ShapeRect::new(0, 0, i16::MAX as u16, 200)]);
    assert_strict_yx_banded(&collapsed);

    // Small radii (<= 0.5) and radius-1 cards whose scanlines collapse to the full rectangle still
    // route through `YxBandBuilder` for strict YX-banding and `0..=i16::MAX` endpoint clamping.
    let max_u16 = i16::MAX as u16;
    for r in [0.4_f32, 1.0_f32] {
        let small_card = NativeViewRoundedClip { rect: [0.0, 0.0, 200.0, 200.0], radii: [r; 4] };
        let occ_draw = make_draw(
            &slot,
            [0.0, 0.0, 200.0, 200.0],
            None,
            0.0,
            false,
            vec![occ([50.0, 50.0, 20.0, 20.0])],
        )
        .with_rounded_clip(Some(small_card));
        let X11SlotPlan::Visible(small_st) = plan_x11_slot(&occ_draw, full) else {
            panic!("expected visible slot for radius {r}");
        };
        let small_rects = small_st.clip_shape.as_deref().expect("occluded small-radius shape");
        assert_strict_yx_banded(small_rects);
        assert_eq!(
            small_rects,
            &[
                X11ShapeRect::new(0, 0, 200, 50),
                X11ShapeRect::new(0, 50, 50, 20),
                X11ShapeRect::new(70, 50, 130, 20),
                X11ShapeRect::new(0, 70, 200, 130),
            ]
        );
        assert_eq!(
            apply_x11_rounded_clip(X11Rect::new(0, 0, 200, 200), Some(small_card), None),
            None
        );

        let huge_small =
            NativeViewRoundedClip { rect: [0.0, 0.0, 40_000.0, 40_000.0], radii: [r; 4] };
        let huge_occ_draw = make_draw(
            &slot,
            [0.0, 0.0, 40_000.0, 40_000.0],
            None,
            0.0,
            false,
            vec![occ([50.0, 50.0, 20.0, 20.0])],
        )
        .with_rounded_clip(Some(huge_small));
        let X11SlotPlan::Visible(huge_st) = plan_x11_slot(&huge_occ_draw, full) else {
            panic!("expected visible huge slot for radius {r}");
        };
        let huge_occ_rects = huge_st.clip_shape.as_deref().expect("clamped huge shape");
        assert_strict_yx_banded(huge_occ_rects);
        assert_eq!(
            huge_occ_rects,
            &[
                X11ShapeRect::new(0, 0, max_u16, 50),
                X11ShapeRect::new(0, 50, 50, 20),
                X11ShapeRect::new(70, 50, max_u16 - 70, 20),
                X11ShapeRect::new(0, 70, max_u16, max_u16 - 70),
            ]
        );
        assert_eq!(
            apply_x11_rounded_clip(huge, Some(huge_small), None),
            Some(vec![X11ShapeRect::new(0, 0, max_u16, max_u16)])
        );

        // Empty, negative, and `>= i16::MAX` base rects are discarded rather than emitted raw.
        let dirty_base = vec![
            X11ShapeRect::new(0, 0, 0, 10),
            X11ShapeRect::new(-10, -10, 5, 5),
            X11ShapeRect::new(i16::MAX, 0, 50, 10),
            X11ShapeRect::new(0, i16::MAX, 10, 50),
        ];
        assert_eq!(
            apply_x11_rounded_clip(huge, Some(huge_small), Some(dirty_base)).as_deref(),
            Some(&[][..])
        );
    }
}