//! Deterministic host-runnable unit tests for Linux/Wayland `El::native_view_under` planning,
//! `wl_subsurface` stacking order, and runtime capability reporting (`Cx::native_view_under_supported`).

use std::cell::Cell;
use std::rc::Rc;

use rune_motion::NodeId;

use crate::{Cx, El, Env, NativeView, NativeViewPlacement, Occluder, Runtime, el, memo};

use super::super::NativeViewDraw;
use super::plan::{
    WaylandAppliedState, WaylandHideReason, WaylandSlotPlan, WaylandStackAnchor, WaylandStackOp,
    plan_wayland_slot, plan_wayland_slot_with_under, shown_matches_wayland_draws,
    shown_matches_wayland_draws_with_under, wayland_stack_steps,
};

fn make_draw(
    slot: &NativeView,
    rect: [f32; 4],
    clip: Option<[f32; 4]>,
    placement: NativeViewPlacement,
    inert: bool,
    occluders: Vec<Occluder>,
) -> NativeViewDraw {
    NativeViewDraw::from_parts(
        NodeId(1),
        slot.id(),
        rect,
        clip,
        0.0,
        false,
        1.0,
        placement,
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

/// Simulates a Wayland compositor's `wl_subsurface` stacking list (bottom-to-top) starting from an
/// arbitrary initial order of `None` (the parent) and `Some(index)` (each visible child).
fn simulate_stack(
    mut order: Vec<Option<usize>>,
    states: &[WaylandAppliedState],
) -> Vec<Option<usize>> {
    for step in wayland_stack_steps(states) {
        let item = Some(step.index);
        let (below, anchor) = match step.op {
            WaylandStackOp::PlaceBelow(a) => (true, a),
            WaylandStackOp::PlaceAbove(a) => (false, a),
        };
        let target = match anchor {
            WaylandStackAnchor::Parent => None,
            WaylandStackAnchor::Slot(i) => Some(i),
        };
        assert_ne!(item, target, "wl_subsurface cannot be placed relative to itself");
        order.retain(|&entry| entry != item);
        let pos = order.iter().position(|&entry| entry == target).expect("sibling present");
        order.insert(if below { pos } else { pos + 1 }, item);
    }
    order
}

#[test]
fn under_slot_stays_visible_behind_occluders_is_non_interactive_and_scales_fractionally() {
    let slot = NativeView::new();
    // 1.5x fractional scale: [30, 45, 300, 150] px -> [20, 30, 200, 100] logical.
    let draw = make_draw(
        &slot,
        [30.0, 45.0, 300.0, 150.0],
        None,
        NativeViewPlacement::Under,
        false,
        vec![occ([40.0, 50.0, 100.0, 60.0])],
    );
    assert_eq!(
        plan_wayland_slot(&draw, 1.5),
        WaylandSlotPlan::Visible(WaylandAppliedState {
            view_id: slot.id(),
            x: 20,
            y: 30,
            w: 200,
            h: 100,
            hit_enabled: false,
            input_clip: None,
            under: true,
        })
    );

    // When `allow_under` is false (e.g. layer-shell overlay), the slot degrades to `Above` and
    // hides behind the intersecting occluder.
    assert_eq!(
        plan_wayland_slot_with_under(&draw, 1.5, false),
        WaylandSlotPlan::Hidden(WaylandHideReason::Occluded)
    );

    // Unoccluded with `allow_under = false` stays interactive `Above`.
    let clean = make_draw(
        &slot,
        [30.0, 45.0, 300.0, 150.0],
        None,
        NativeViewPlacement::Under,
        false,
        vec![],
    );
    assert_eq!(
        plan_wayland_slot_with_under(&clean, 1.5, false),
        WaylandSlotPlan::Visible(WaylandAppliedState {
            view_id: slot.id(),
            x: 20,
            y: 30,
            w: 200,
            h: 100,
            hit_enabled: true,
            input_clip: None,
            under: false,
        })
    );
}

#[test]
fn under_slot_respects_self_clipped_and_keeps_empty_input_region() {
    let slot = NativeView::new();
    let clipped = make_draw(
        &slot,
        [20.0, 40.0, 200.0, 100.0],
        Some([20.0, 80.0, 200.0, 60.0]),
        NativeViewPlacement::Under,
        false,
        vec![occ([20.0, 90.0, 40.0, 20.0])],
    );
    assert_eq!(
        plan_wayland_slot(&clipped, 2.0),
        WaylandSlotPlan::Hidden(WaylandHideReason::PartiallyClipped)
    );

    slot.set_self_clipped(true);
    assert_eq!(
        plan_wayland_slot(&clipped, 2.0),
        WaylandSlotPlan::Visible(WaylandAppliedState {
            view_id: slot.id(),
            x: 10,
            y: 40,
            w: 100,
            h: 30,
            hit_enabled: false,
            input_clip: None,
            under: true,
        })
    );
}

#[test]
fn stack_steps_order_multiple_under_and_above_slots_around_parent() {
    let slots = [
        NativeView::new(),
        NativeView::new(),
        NativeView::new(),
        NativeView::new(),
        NativeView::new(),
    ];
    // Interleaved paint order: U0, A0, U1, U2, A1.
    let placements = [
        NativeViewPlacement::Under,
        NativeViewPlacement::Above,
        NativeViewPlacement::Under,
        NativeViewPlacement::Under,
        NativeViewPlacement::Above,
    ];
    let draws: Vec<_> = slots
        .iter()
        .zip(placements)
        .map(|(s, p)| make_draw(s, [0.0, 0.0, 100.0, 100.0], None, p, false, vec![]))
        .collect();
    let states: Vec<_> = draws
        .iter()
        .map(|d| match plan_wayland_slot(d, 1.0) {
            WaylandSlotPlan::Visible(st) => st,
            other => panic!("expected visible, got {other:?}"),
        })
        .collect();

    // Start from a scrambled order (as if slots flipped between Above and Under).
    let initial = vec![Some(4), Some(1), None, Some(3), Some(0), Some(2)];
    let final_order = simulate_stack(initial, &states);
    // Expected bottom-to-top: U0 (0), U1 (2), U2 (3), parent (None), A0 (1), A1 (4).
    assert_eq!(final_order, vec![Some(0), Some(2), Some(3), None, Some(1), Some(4)]);

    // Unchanged draws match (keeping settled subsurfaces desynchronized with zero re-stacking).
    assert!(shown_matches_wayland_draws(&states, &draws, 1.0));
    assert!(!shown_matches_wayland_draws_with_under(&states, &draws, 1.0, false));

    // Flipping U0 from Under to Above invalidates `shown_matches_wayland_draws` and re-stacks it.
    let mut flipped_draws = draws;
    flipped_draws[0] = make_draw(
        &slots[0],
        [0.0, 0.0, 100.0, 100.0],
        None,
        NativeViewPlacement::Above,
        false,
        vec![],
    );
    assert!(!shown_matches_wayland_draws(&states, &flipped_draws, 1.0));
    let flipped_states: Vec<_> = flipped_draws
        .iter()
        .map(|d| match plan_wayland_slot(d, 1.0) {
            WaylandSlotPlan::Visible(st) => st,
            other => panic!("expected visible, got {other:?}"),
        })
        .collect();
    let flipped_order = simulate_stack(final_order, &flipped_states);
    assert_eq!(flipped_order, vec![Some(2), Some(3), None, Some(0), Some(1), Some(4)]);
}

#[test]
fn cx_native_view_under_supported_defaults_false_and_invalidates_memos() {
    struct State {
        seen: Rc<Cell<bool>>,
        memo_runs: Rc<Cell<u32>>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let sup = cx.native_view_under_supported();
        s.seen.set(sup);
        let mut sub: Cx<()> = cx.retype();
        sub.clear_chrome();
        assert!(!sub.native_view_under_supported());
        let runs = Rc::clone(&s.memo_runs);
        memo("native-view-under-supported-memo", 0u32, move || {
            runs.set(runs.get() + 1);
            el().size(if sup { 80.0 } else { 40.0 }, 20.0)
        })
    }
    let seen = Rc::new(Cell::new(true));
    let memo_runs = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State { seen: Rc::clone(&seen), memo_runs: Rc::clone(&memo_runs) },
        view,
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!seen.get());
    assert_eq!(memo_runs.get(), 1);

    // No-op write does not rebuild the memo.
    rt.set_native_view_under_supported(false);
    rt.frame(0.0);
    assert_eq!(memo_runs.get(), 1);

    rt.set_native_view_under_supported(true);
    rt.frame(0.0);
    assert!(seen.get());
    assert_eq!(memo_runs.get(), 2);

    rt.set_native_view_under_supported(false);
    rt.frame(0.0);
    assert!(!seen.get());
    assert_eq!(memo_runs.get(), 3);
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn linux_el_native_view_under_gates_on_runtime_capability_and_keeps_const_false() {
    use crate::{BlendMode, Color};
    assert!(!NativeView::under_supported());

    struct State {
        slot: NativeView,
        modal: bool,
    }
    let has_punch = |rt: &Runtime<State>| {
        rt.instances.iter().any(|q| {
            q.kind() == Some(crate::render::Kind::Layer)
                && q.layer_blend_mode() == BlendMode::DstOut
        })
    };
    let mut rt = Runtime::new(
        State { slot: NativeView::new(), modal: false },
        |s, _| {
            let mut root = el()
                .size(200.0, 120.0)
                .fill(Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 })
                .child(el().key("video").size(160.0, 90.0).native_view_under(&s.slot));
            if s.modal {
                root = root.child(
                    el().key("modal")
                        .modal(true, |_: &mut State| {})
                        .absolute(10.0, 10.0)
                        .size(100.0, 60.0)
                        .fill(Color { r: 0.2, g: 0.2, b: 0.2, a: 1.0 }),
                );
            }
            root
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );

    // Unsupported (e.g. X11, layer-shell, headless): degrades to Above with no DstOut punch.
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].placement, NativeViewPlacement::Above);
    assert!(!has_punch(&rt));

    // Supported (Wayland xdg_toplevel): emits Under and punches DstOut hole immediately.
    rt.set_native_view_under_supported(true);
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].placement, NativeViewPlacement::Under);
    assert!(has_punch(&rt));

    // Behind a modal: Under stays visible and inert; degrading back to Above omits it.
    rt.update(|s, _| s.modal = true);
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].placement, NativeViewPlacement::Under);
    assert!(rt.native_views()[0].inert);

    rt.set_native_view_under_supported(false);
    rt.frame(0.0);
    assert!(rt.native_views().is_empty());
    assert!(!has_punch(&rt));
}
