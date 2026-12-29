use super::*;
use crate::color::Color;
use crate::el::{Drag, El, Phase, ScrollSpec, col, el, row, text, text_input};
use crate::{DragItem, memo};
use crate::runtime::{Env, Runtime};
use crate::{Key, KeyEvent, TouchPhase};

// ── Pure state machine unit tests ────────────────────────────────────────────

#[test]
fn step_claim_threshold_wobble_yield_diagonal_and_dual_axes() {
    let h_node = NodeId(1);
    let v_node = NodeId(2);

    // 1. Exact threshold stays pending; wobble across axis within threshold then lead along claims.
    let mut state = DragClaim::Unchecked;
    let c = ClaimCandidates { horizontal: Some(ClaimAxis { node: h_node, threshold: 4.0, ratio: 1.0 }), vertical: None };
    assert!(step_claim(&mut state, ClaimEvent::Discover(c)).is_empty());
    assert!(step_claim(&mut state, ClaimEvent::Move { dx: 4.0, dy: 0.0 }).is_empty());
    assert!(matches!(state, DragClaim::Pending(_)));
    assert!(step_claim(&mut state, ClaimEvent::Move { dx: 1.0, dy: 3.5 }).is_empty());
    assert!(matches!(state, DragClaim::Pending(_)));
    let eff: Vec<_> = step_claim(&mut state, ClaimEvent::Move { dx: 5.0, dy: 3.5 }).into_iter().collect();
    assert_eq!(eff, vec![ClaimEffect::Claim { node: h_node, horizontal: true }]);
    assert_eq!(state, DragClaim::Settled);

    // 2. Across-axis past threshold yields permanently even if later moving far along axis.
    let mut state = DragClaim::Unchecked;
    let _ = step_claim(&mut state, ClaimEvent::Discover(c));
    assert!(step_claim(&mut state, ClaimEvent::Move { dx: 1.0, dy: 5.0 }).is_empty());
    assert_eq!(state, DragClaim::Settled);
    assert!(step_claim(&mut state, ClaimEvent::Move { dx: 80.0, dy: 5.0 }).is_empty());

    // 3. Exact 45-degree diagonal beyond threshold does not claim and yields.
    let mut state = DragClaim::Unchecked;
    let _ = step_claim(&mut state, ClaimEvent::Discover(c));
    assert!(step_claim(&mut state, ClaimEvent::Move { dx: 6.0, dy: 6.0 }).is_empty());
    assert_eq!(state, DragClaim::Settled);

    // 4. Single-jump diagonal where claimed axis leads still claims.
    let mut state = DragClaim::Unchecked;
    let _ = step_claim(&mut state, ClaimEvent::Discover(c));
    let eff: Vec<_> = step_claim(&mut state, ClaimEvent::Move { dx: 10.0, dy: 5.0 }).into_iter().collect();
    assert_eq!(eff, vec![ClaimEffect::Claim { node: h_node, horizontal: true }]);

    // 5. Dual orthogonal claimers with different thresholds: lower-threshold axis yields while
    //    higher-threshold axis stays pending and can still claim.
    let mut state = DragClaim::Unchecked;
    let dual = ClaimCandidates {
        horizontal: Some(ClaimAxis { node: h_node, threshold: 4.0, ratio: 1.0 }),
        vertical: Some(ClaimAxis { node: v_node, threshold: 12.0, ratio: 1.0 }),
    };
    let _ = step_claim(&mut state, ClaimEvent::Discover(dual));
    assert!(step_claim(&mut state, ClaimEvent::Move { dx: 0.0, dy: 6.0 }).is_empty());
    assert_eq!(
        state,
        DragClaim::Pending(ClaimCandidates { horizontal: None, vertical: Some(ClaimAxis { node: v_node, threshold: 12.0, ratio: 1.0 }) })
    );
    let eff: Vec<_> = step_claim(&mut state, ClaimEvent::Move { dx: 0.0, dy: 14.0 }).into_iter().collect();
    assert_eq!(eff, vec![ClaimEffect::Claim { node: v_node, horizontal: false }]);
    assert_eq!(state, DragClaim::Settled);
}

// ── Mouse claiming, click-with-slip, pressed visual, focus, own on_press ─────

#[derive(Default)]
struct Pager {
    drags: Vec<(Phase, bool, f32, f32, f32, f32)>,
    taps: u32,
    pager_taps: u32,
}

fn pager_view(_: &Pager, _: &mut crate::Cx<Pager>) -> El {
    row().key("pager")
        .size(200.0, 120.0)
        .on_press(|s: &mut Pager| s.pager_taps += 1)
        .on_drag(|s: &mut Pager, d: &mut Drag, _| {
            s.drags.push((d.phase, d.cancelled(), d.x, d.dx, d.dy, d.start_x));
        })
        .claims_drag_axis(true)
        .child(
            el().key("card")
                .size(100.0, 120.0)
                .focusable(true)
                .press(Color::WHITE)
                .on_press(|s: &mut Pager| s.taps += 1),
        )
}

#[test]
fn mouse_click_with_slip_still_clicks_and_wobble_then_drag_claims() {
    let mut rt = Runtime::new(Pager::default(), pager_view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Small slip within threshold still clicks the child and never triggers the pager.
    let slip = crate::drag_out::DRAG_THRESHOLD * 0.5;
    rt.pointer_move(30.0, 60.0);
    rt.pointer_down(30.0, 60.0);
    rt.pointer_move(30.0 + slip, 60.0 + 1.0);
    rt.pointer_up(30.0 + slip, 60.0 + 1.0);
    rt.frame(0.0);
    assert_eq!(rt.state.taps, 1);
    assert_eq!(rt.state.pager_taps, 0);
    assert!(rt.state.drags.is_empty());

    // 2. Wobble across the axis within threshold, then drag along the axis: pager claims!
    rt.pointer_move(30.0, 60.0);
    rt.pointer_down(30.0, 60.0);
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("card"));
    let card_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("card")).unwrap().id;
    assert_eq!(rt.scene.store().target(card_id, crate::runtime::P_PRESS), Some(1.0));

    // Cross-axis wobble within threshold stays undecided.
    rt.pointer_move(30.0, 60.0 + slip);
    rt.frame(0.0);
    assert!(rt.state.drags.is_empty(), "wobble within threshold must stay undecided");

    // Move along horizontal axis past threshold: claims!
    rt.pointer_move(70.0, 60.0 + slip);
    rt.frame(0.0);
    // Child loses pressed visual look while keeping focus.
    assert_eq!(rt.scene.store().target(card_id, crate::runtime::P_PRESS), Some(0.0));
    assert_eq!(rt.focused_key().as_deref(), Some("card"), "child must keep focus after claim");

    rt.pointer_up(70.0, 60.0 + slip);
    rt.frame(0.0);
    assert_eq!(rt.state.taps, 1, "claimed press must not click child");
    assert_eq!(rt.state.pager_taps, 0, "claiming element's own on_press must not run");
    assert_eq!(
        rt.state.drags,
        vec![
            (Phase::Down, false, 30.0, 0.0, 0.0, 30.0),
            (Phase::Move, false, 70.0, 40.0, slip, 30.0),
            (Phase::Up, false, 70.0, 40.0, slip, 30.0),
        ]
    );
}

#[test]
fn claiming_element_own_on_press_does_not_run_even_below_click_slop() {
    fn view(_: &Pager, _: &mut crate::Cx<Pager>) -> El {
        row().key("pager")
            .size(200.0, 120.0)
            .drag_threshold(2.0)
            .on_press(|s: &mut Pager| s.pager_taps += 1)
            .on_drag(|s: &mut Pager, d: &mut Drag, _| {
                s.drags.push((d.phase, d.cancelled(), d.x, d.dx, d.dy, d.start_x));
            })
            .claims_drag_axis(true)
            .child(el().key("card").size(100.0, 120.0).on_press(|s: &mut Pager| s.taps += 1))
    }
    let mut rt = Runtime::new(Pager::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(30.0, 60.0);
    rt.pointer_down(30.0, 60.0);
    // 3 pt exceeds drag_threshold(2.0) but is still within CLICK_SLOP (4.0).
    rt.pointer_move(33.0, 60.0);
    rt.pointer_up(33.0, 60.0);
    rt.frame(0.0);
    assert_eq!(rt.state.taps, 0);
    assert_eq!(rt.state.pager_taps, 0, "claiming element's own on_press must never fire for a claimed drag");
    let phases: Vec<_> = rt.state.drags.iter().map(|d| (d.0, d.1)).collect();
    assert_eq!(phases, vec![(Phase::Down, false), (Phase::Move, false), (Phase::Up, false)]);
}

#[test]
fn mouse_cross_axis_travel_yields_permanently_for_rest_of_press() {
    let mut rt = Runtime::new(Pager::default(), pager_view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let over = crate::drag_out::DRAG_THRESHOLD + 2.0;

    rt.pointer_move(30.0, 40.0);
    rt.pointer_down(30.0, 40.0);
    // Travel across the claimed horizontal axis first -> permanently yields.
    rt.pointer_move(30.0, 40.0 + over);
    // Subsequent large travel along the horizontal axis must NOT claim.
    rt.pointer_move(140.0, 40.0 + over);
    // Release back inside the card still clicks it.
    rt.pointer_move(40.0, 40.0 + over);
    rt.pointer_up(40.0, 40.0 + over);
    rt.frame(0.0);

    assert!(rt.state.drags.is_empty(), "cross-axis yield must hold for the rest of the press");
    assert_eq!(rt.state.taps, 1);
}

#[test]
fn vertical_claim_and_custom_drag_threshold() {
    #[derive(Default)]
    struct Sheet {
        drags: Vec<(Phase, f32)>,
        taps: u32,
    }
    fn view(_: &Sheet, _: &mut crate::Cx<Sheet>) -> El {
        col().key("sheet")
            .size(200.0, 200.0)
            .drag_threshold(12.0)
            .on_drag(|s: &mut Sheet, d: &mut Drag, _| s.drags.push((d.phase, d.dy)))
            .claims_drag_axis(false)
            .child(el().key("btn").size(200.0, 80.0).on_press(|s: &mut Sheet| s.taps += 1))
    }
    let mut rt = Runtime::new(Sheet::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 10 pt vertical move stays below drag_threshold(12.0): clicks child.
    rt.pointer_move(50.0, 20.0);
    rt.pointer_down(50.0, 20.0);
    rt.pointer_move(50.0, 30.0);
    rt.pointer_up(50.0, 30.0);
    rt.frame(0.0);
    assert_eq!(rt.state.taps, 1);
    assert!(rt.state.drags.is_empty());

    // 16 pt vertical move exceeds drag_threshold(12.0): sheet claims!
    rt.pointer_move(50.0, 20.0);
    rt.pointer_down(50.0, 20.0);
    rt.pointer_move(50.0, 36.0);
    rt.pointer_up(50.0, 36.0);
    rt.frame(0.0);
    assert_eq!(rt.state.taps, 1);
    assert_eq!(rt.state.drags, vec![(Phase::Down, 0.0), (Phase::Move, 16.0), (Phase::Up, 16.0)]);
}

#[test]
fn nested_orthogonal_claimers_route_each_axis_to_its_owner() {
    #[derive(Default)]
    struct Nested {
        sheet: Vec<Phase>,
        carousel: Vec<Phase>,
        taps: u32,
    }
    fn view(_: &Nested, _: &mut crate::Cx<Nested>) -> El {
        col().key("sheet")
            .size(200.0, 200.0)
            .on_drag(|s: &mut Nested, d: &mut Drag, _| s.sheet.push(d.phase))
            .claims_drag_axis(false)
            .child(
                row().key("carousel")
                    .size(200.0, 120.0)
                    .on_drag(|s: &mut Nested, d: &mut Drag, _| s.carousel.push(d.phase))
                    .claims_drag_axis(true)
                    .child(el().key("card").size(100.0, 120.0).on_press(|s: &mut Nested| s.taps += 1)),
            )
    }
    let mut rt = Runtime::new(Nested::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Horizontal drag claims carousel.
    rt.pointer_move(30.0, 50.0);
    rt.pointer_down(30.0, 50.0);
    rt.pointer_move(80.0, 50.0);
    rt.pointer_up(80.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.carousel, vec![Phase::Down, Phase::Move, Phase::Up]);
    assert!(rt.state.sheet.is_empty());
    assert_eq!(rt.state.taps, 0);

    // Vertical drag yields horizontal carousel and claims outer vertical sheet.
    rt.state.carousel.clear();
    rt.pointer_move(30.0, 50.0);
    rt.pointer_down(30.0, 50.0);
    rt.pointer_move(30.0, 100.0);
    rt.pointer_up(30.0, 100.0);
    rt.frame(0.0);
    assert_eq!(rt.state.sheet, vec![Phase::Down, Phase::Move, Phase::Up]);
    assert!(rt.state.carousel.is_empty());
    assert_eq!(rt.state.taps, 0);
}

// ── Child protection (on_drag, drag_out, text_input, selectable text) ────────

#[test]
fn descendants_that_drag_for_themselves_keep_their_press() {
    struct Protected {
        pager_drags: Vec<Phase>,
        slider_drags: Vec<Phase>,
        drag_out_starts: u32,
        edit: crate::TextEdit,
    }
    fn view(s: &Protected, _: &mut crate::Cx<Protected>) -> El {
        col().key("pager")
            .size(240.0, 240.0)
            .drag_threshold(2.0)
            .on_drag(|s: &mut Protected, d: &mut Drag, _| s.pager_drags.push(d.phase))
            .claims_drag_axis(true)
            .child(
                el().key("slider")
                    .size(240.0, 40.0)
                    .on_drag(|s: &mut Protected, d: &mut Drag, _| s.slider_drags.push(d.phase)),
            )
            .child(
                el().key("draggable-item")
                    .size(240.0, 40.0)
                    .drag_threshold(12.0)
                    .drag_out(|_: &Protected| Some(DragItem::new().text("item")))
                    .on_drag_start(|s: &mut Protected, _| s.drag_out_starts += 1),
            )
            .child(
                text_input(&s.edit, crate::TextStyle::new(14.0, 400.0))
                    .key("field")
                    .label("field")
                    .size(240.0, 40.0)
                    .on_edit(|s: &mut Protected| &mut s.edit),
            )
            .child(
                text("direct selectable copy")
                    .key("direct-sel")
                    .font(crate::TextStyle::new(14.0, 400.0))
                    .size(240.0, 40.0)
                    .selectable(true),
            )
            .child(
                el().key("card-sel")
                    .size(240.0, 40.0)
                    .on_press(|_: &mut Protected| {})
                    .child(
                        text("card selectable copy")
                            .key("inner-sel")
                            .font(crate::TextStyle::new(14.0, 400.0))
                            .size(240.0, 40.0)
                            .selectable(true),
                    ),
            )
    }
    let mut rt = Runtime::new(
        Protected {
            pager_drags: Vec::new(),
            slider_drags: Vec::new(),
            drag_out_starts: 0,
            edit: crate::TextEdit::new("hello world"),
        },
        view,
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. on_drag slider child keeps mouse drag.
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(100.0, 20.0);
    rt.pointer_up(100.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.state.slider_drags, vec![Phase::Down, Phase::Move, Phase::Up]);
    assert!(rt.state.pager_drags.is_empty());

    // 2. on_drag slider child keeps touch drag too.
    rt.state.slider_drags.clear();
    rt.touch(1, TouchPhase::Started, 20.0, 20.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 20.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 100.0, 20.0, 0.02);
    rt.frame(0.02);
    assert_eq!(rt.state.slider_drags.last(), Some(&Phase::Up));
    assert!(rt.state.pager_drags.is_empty());

    // 3. drag_out child keeps press even when pager's threshold (2.0) < child's threshold (12.0).
    rt.pointer_move(20.0, 60.0);
    rt.pointer_down(20.0, 60.0);
    rt.pointer_move(26.0, 60.0); // past pager's 2.0, below child's 12.0
    rt.frame(0.0);
    assert!(rt.state.pager_drags.is_empty(), "pager must not steal before drag_out threshold");
    rt.pointer_move(40.0, 60.0); // past child's 12.0 -> starts drag_out
    rt.pointer_up(40.0, 60.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drag_out_starts, 1);
    assert!(rt.state.pager_drags.is_empty());

    // 4. text_input keeps mouse drag (selects text, pager never claims).
    // Drag on the first line (y = 80..~97); multi-line clicks below the last line snap to EOF.
    rt.pointer_move(10.0, 90.0);
    rt.pointer_down(10.0, 90.0);
    rt.pointer_move(80.0, 90.0);
    rt.pointer_up(80.0, 90.0);
    rt.frame(0.0);
    assert!(rt.state.pager_drags.is_empty(), "mouse drag on text_input must not claim pager");
    assert!(!rt.state.edit.selected().is_empty(), "mouse drag on text_input must select text");

    // 5. Selectable text directly inside pager keeps mouse drag and selects text.
    rt.pointer_move(10.0, 130.0);
    rt.pointer_down(10.0, 130.0);
    rt.pointer_move(90.0, 130.0);
    rt.pointer_up(90.0, 130.0);
    rt.frame(0.0);
    assert!(rt.state.pager_drags.is_empty(), "mouse drag on direct selectable text must not claim pager");
    assert!(rt.selected_text().is_some_and(|t| !t.is_empty()), "direct selectable text must select");

    // 6. Selectable text inside a pressable card inside pager keeps mouse drag and selects text.
    rt.pointer_move(10.0, 170.0);
    rt.pointer_down(10.0, 170.0);
    rt.pointer_move(90.0, 170.0);
    rt.pointer_up(90.0, 170.0);
    rt.frame(0.0);
    assert!(rt.state.pager_drags.is_empty(), "mouse drag on card selectable text must not claim pager");
    assert!(rt.selected_text().is_some_and(|t| !t.is_empty()), "card selectable text must select");
}

// ── Innermost ancestor, inert, and modal gating ──────────────────────────────

#[test]
fn innermost_claiming_ancestor_wins_for_same_axis() {
    #[derive(Default)]
    struct Nest {
        outer: Vec<Phase>,
        inner: Vec<Phase>,
        taps: u32,
    }
    fn view(_: &Nest, _: &mut crate::Cx<Nest>) -> El {
        row().key("outer")
            .size(200.0, 120.0)
            .drag_threshold(2.0)
            .on_drag(|s: &mut Nest, d: &mut Drag, _| s.outer.push(d.phase))
            .claims_drag_axis(true)
            .child(
                row().key("inner")
                    .size(200.0, 120.0)
                    .drag_threshold(10.0)
                    .on_drag(|s: &mut Nest, d: &mut Drag, _| s.inner.push(d.phase))
                    .claims_drag_axis(true)
                    .child(el().key("card").size(100.0, 120.0).on_press(|s: &mut Nest| s.taps += 1)),
            )
    }
    let mut rt = Runtime::new(Nest::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 6 pt > outer(2.0) but <= inner(10.0): outer must NOT preempt innermost inner!
    rt.pointer_move(20.0, 50.0);
    rt.pointer_down(20.0, 50.0);
    rt.pointer_move(26.0, 50.0);
    rt.frame(0.0);
    assert!(rt.state.outer.is_empty() && rt.state.inner.is_empty());

    // 14 pt > inner(10.0): innermost inner claims!
    rt.pointer_move(34.0, 50.0);
    rt.pointer_up(34.0, 50.0);
    rt.frame(0.0);
    assert!(rt.state.outer.is_empty());
    assert_eq!(rt.state.inner, vec![Phase::Down, Phase::Move, Phase::Up]);
    assert_eq!(rt.state.taps, 0);
}

#[test]
fn inert_and_behind_modal_ancestors_do_not_claim() {
    #[derive(Default)]
    struct Gate {
        modal_open: bool,
        outer_inert: bool,
        outer_drags: Vec<Phase>,
        modal_drags: Vec<Phase>,
        taps: u32,
    }
    fn view(s: &Gate, _: &mut crate::Cx<Gate>) -> El {
        let mut root = col().key("outer")
            .size(200.0, 200.0)
            .on_drag(|s: &mut Gate, d: &mut Drag, _| s.outer_drags.push(d.phase))
            .claims_drag_axis(true)
            .child(el().key("bg-card").size(200.0, 80.0).on_press(|s: &mut Gate| s.taps += 1));
        if s.outer_inert {
            root = root.inert();
        }
        if s.modal_open {
            root = root.child(
                col().key("dialog")
                    .absolute(0.0, 0.0)
                    .size(200.0, 200.0)
                    .modal(false, |_: &mut Gate| {})
                    .child(el().key("modal-btn").size(200.0, 80.0).on_press(|s: &mut Gate| s.taps += 1))
                    .child(
                        row().key("modal-pager")
                            .size(200.0, 80.0)
                            .on_drag(|s: &mut Gate, d: &mut Drag, _| s.modal_drags.push(d.phase))
                            .claims_drag_axis(true)
                            .child(el().key("modal-card").size(200.0, 80.0).on_press(|s: &mut Gate| s.taps += 1)),
                    ),
            );
        }
        root
    }

    // 1. Ancestor behind open modal must NOT claim a drag started on a button inside the modal.
    let mut rt = Runtime::new(
        Gate { modal_open: true, ..Default::default() },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(20.0, 40.0);
    rt.pointer_down(20.0, 40.0);
    rt.pointer_move(100.0, 40.0);
    rt.pointer_up(100.0, 40.0);
    rt.frame(0.0);
    assert!(rt.state.outer_drags.is_empty(), "ancestor behind modal must not claim");
    assert_eq!(rt.state.taps, 1, "button inside modal keeps its press");

    // 2. Claiming ancestor INSIDE the open modal DOES claim.
    rt.pointer_move(20.0, 120.0);
    rt.pointer_down(20.0, 120.0);
    rt.pointer_move(100.0, 120.0);
    rt.pointer_up(100.0, 120.0);
    rt.frame(0.0);
    assert_eq!(rt.state.modal_drags, vec![Phase::Down, Phase::Move, Phase::Up]);
    assert!(rt.state.outer_drags.is_empty());

    // 3. Ancestor that turns inert mid-press before threshold does not claim.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(0.0);
    rt.pointer_move(20.0, 40.0);
    rt.pointer_down(20.0, 40.0);
    rt.pointer_move(21.0, 40.0); // discovers outer while still below threshold
    rt.update(|s, _| s.outer_inert = true);
    rt.frame(0.0);
    rt.pointer_move(100.0, 40.0);
    rt.pointer_up(100.0, 40.0);
    rt.frame(0.0);
    assert!(rt.state.outer_drags.is_empty(), "inert ancestor must not claim");
}

// ── Cancel, Escape, second primary press, unmount mid-drag ───────────────────

#[test]
fn claimed_drag_handles_escape_cancel_pointer_second_press_and_unmount() {
    #[derive(Default)]
    struct CancelState {
        mounted: bool,
        drags: Vec<(Phase, bool, f32)>,
        other_taps: u32,
    }
    fn view(s: &CancelState, _: &mut crate::Cx<CancelState>) -> El {
        let mut root = col().key("root").size(200.0, 160.0);
        if s.mounted {
            root = root.child(
                row().key("pager")
                    .size(200.0, 100.0)
                    .on_drag(|s: &mut CancelState, d: &mut Drag, _| s.drags.push((d.phase, d.cancelled(), d.dx)))
                    .claims_drag_axis(true)
                    .child(el().key("card").size(100.0, 100.0).on_press(|_: &mut CancelState| {})),
            );
        }
        root.child(el().key("other").size(200.0, 60.0).on_press(|s: &mut CancelState| s.other_taps += 1))
    }
    let mut rt = Runtime::new(
        CancelState { mounted: true, ..Default::default() },
        view,
        (200.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Escape cancels claimed drag cleanly.
    rt.pointer_move(20.0, 50.0);
    rt.pointer_down(20.0, 50.0);
    rt.pointer_move(60.0, 50.0);
    rt.key(KeyEvent::from(Key::Escape));
    rt.pointer_up(60.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, false, 0.0), (Phase::Move, false, 40.0), (Phase::Up, true, 40.0)]);

    // 1b. cancel_pointer() cancels claimed drag cleanly.
    rt.state.drags.clear();
    rt.pointer_move(20.0, 50.0);
    rt.pointer_down(20.0, 50.0);
    rt.pointer_move(60.0, 50.0);
    rt.cancel_pointer();
    rt.pointer_up(60.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, false, 0.0), (Phase::Move, false, 40.0), (Phase::Up, true, 40.0)]);

    // 2. Second primary press without prior release cancels claimed drag and clicks the new target.
    rt.state.drags.clear();
    rt.pointer_move(20.0, 50.0);
    rt.pointer_down(20.0, 50.0);
    rt.pointer_move(60.0, 50.0);
    rt.pointer_down(50.0, 130.0);
    rt.pointer_up(50.0, 130.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, false, 0.0), (Phase::Move, false, 40.0), (Phase::Up, true, 40.0)]);
    assert_eq!(rt.state.other_taps, 1);

    // 3. Unmounting claiming element mid-drag delivers cancelled Up via fallback handler.
    rt.state.drags.clear();
    rt.pointer_move(20.0, 50.0);
    rt.pointer_down(20.0, 50.0);
    rt.pointer_move(60.0, 50.0);
    rt.frame(0.0);
    rt.update(|s, _| s.mounted = false);
    rt.frame(0.0);
    rt.pointer_up(60.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, false, 0.0), (Phase::Move, false, 40.0), (Phase::Up, true, 40.0)]);
}

// ── Touch slop and scroll viewport arbitration ───────────────────────────────

#[test]
fn touch_claims_along_axis_and_pans_perpendicular_scroll_view() {
    #[derive(Default)]
    struct TouchPager {
        drags: Vec<(Phase, bool, f32, f32)>,
        taps: u32,
    }
    fn view(_: &TouchPager, _: &mut crate::Cx<TouchPager>) -> El {
        row().key("pager")
            .size(200.0, 200.0)
            .on_drag(|s: &mut TouchPager, d: &mut Drag, _| s.drags.push((d.phase, d.cancelled(), d.dx, d.dy)))
            .claims_drag_axis(true)
            .child(
                col().key("vlist")
                    .size(200.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..20).map(|i| {
                        el().key(format!("row{i}"))
                            .w_full()
                            .h(40.0)
                            .on_press(|s: &mut TouchPager| s.taps += 1)
                    })),
            )
    }
    let mut rt = Runtime::new(TouchPager::default(), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    let vlist = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("vlist")).unwrap().id;

    // 1. Tap within TOUCH_SLOP clicks row and triggers no pager drag.
    rt.touch(1, TouchPhase::Started, 100.0, 60.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 103.0, 61.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 103.0, 61.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 1);
    assert!(rt.state.drags.is_empty());
    assert_eq!(rt.scroll.scrolls[&vlist].offset, 0.0);

    // 2. Horizontal swipe past TOUCH_SLOP claims pager and keeps vertical scroll still.
    rt.touch(2, TouchPhase::Started, 100.0, 60.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 140.0, 62.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 140.0, 62.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 1, "claimed touch must not click row");
    assert_eq!(rt.scroll.scrolls[&vlist].offset, 0.0, "horizontal claim must not pan vertical list");
    assert_eq!(rt.state.drags.first(), Some(&(Phase::Down, false, 0.0, 0.0)));
    assert!(rt.state.drags.iter().any(|&(p, c, dx, _)| p == Phase::Move && !c && dx == 40.0));
    assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, false, 40.0, 2.0)));

    // 3. Vertical swipe past TOUCH_SLOP pans vertical scroll view and does not drag pager.
    rt.state.drags.clear();
    rt.touch(3, TouchPhase::Started, 100.0, 120.0, 0.20);
    rt.touch(3, TouchPhase::Moved, 102.0, 60.0, 0.22);
    rt.touch(3, TouchPhase::Ended, 102.0, 60.0, 0.24);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 1);
    assert!(rt.state.drags.is_empty(), "vertical swipe must not drag horizontal pager");
    assert!(rt.scroll.scrolls[&vlist].offset >= 50.0, "vertical swipe must pan list, got {}", rt.scroll.scrolls[&vlist].offset);

    // 4. Touch cancelled mid-claimed-drag delivers cancelled Phase::Up.
    rt.touch(4, TouchPhase::Started, 100.0, 60.0, 0.30);
    rt.touch(4, TouchPhase::Moved, 140.0, 60.0, 0.32);
    rt.touch(4, TouchPhase::Cancelled, 140.0, 60.0, 0.34);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drags.last().map(|&(p, c, ..)| (p, c)), Some((Phase::Up, true)));
}

#[test]
fn touch_inner_same_axis_scroll_pans_first_while_outer_same_axis_scroll_yields_to_inner_claimer() {
    #[derive(Default)]
    struct SameAxis {
        outer_pager: Vec<Phase>,
        inner_pager: Vec<Phase>,
    }
    fn view(_: &SameAxis, _: &mut crate::Cx<SameAxis>) -> El {
        col().key("root").size(200.0, 200.0)
            // Top half: horizontal pager wrapping an INNER horizontal scroll_x strip.
            .child(
                row().key("outer-pager")
                    .size(200.0, 100.0)
                    .on_drag(|s: &mut SameAxis, d: &mut Drag, _| s.outer_pager.push(d.phase))
                    .claims_drag_axis(true)
                    .child(
                        row().key("inner-hscroll")
                            .size(200.0, 100.0)
                            .scroll_x()
                            .children((0..10).map(|i| {
                                el().key(format!("chip{i}")).size(80.0, 100.0).on_press(|_: &mut SameAxis| {})
                            })),
                    ),
            )
            // Bottom half: OUTER horizontal scroll_x wrapping an INNER horizontal pager.
            .child(
                row().key("outer-hscroll")
                    .size(200.0, 100.0)
                    .scroll_x()
                    .child(
                        row().key("inner-pager")
                            .size(400.0, 100.0)
                            .on_drag(|s: &mut SameAxis, d: &mut Drag, _| s.inner_pager.push(d.phase))
                            .claims_drag_axis(true)
                            .child(el().key("card").size(200.0, 100.0).on_press(|_: &mut SameAxis| {})),
                    ),
            )
    }
    let mut rt = Runtime::new(SameAxis::default(), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    let inner_h = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("inner-hscroll")).unwrap().id;
    let outer_h = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("outer-hscroll")).unwrap().id;

    // 1. Inner scroll_x inside outer-pager pans horizontally first.
    rt.touch(1, TouchPhase::Started, 150.0, 50.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 80.0, 50.0, 0.02);
    rt.touch(1, TouchPhase::Ended, 80.0, 50.0, 0.04);
    rt.frame(1.0 / 60.0);
    assert!(rt.scroll.scrolls[&inner_h].x.offset >= 50.0, "inner scroll_x must pan first");
    assert!(rt.state.outer_pager.is_empty(), "outer pager must yield to inner same-axis scroll");

    // 2. Inner pager inside outer-hscroll claims horizontally first.
    rt.touch(2, TouchPhase::Started, 150.0, 150.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 80.0, 150.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 80.0, 150.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll.scrolls[&outer_h].x.offset, 0.0, "outer scroll_x must yield to inner pager");
    assert_eq!(rt.state.inner_pager.first(), Some(&Phase::Down));
    assert_eq!(rt.state.inner_pager.last(), Some(&Phase::Up));
}

#[test]
fn touch_vertical_sheet_yields_to_inner_vertical_scroll_but_claims_from_header_button() {
    #[derive(Default)]
    struct Sheet {
        drags: Vec<Phase>,
        taps: u32,
    }
    fn view(_: &Sheet, _: &mut crate::Cx<Sheet>) -> El {
        col().key("sheet")
            .size(200.0, 200.0)
            .on_drag(|s: &mut Sheet, d: &mut Drag, _| s.drags.push(d.phase))
            .claims_drag_axis(false)
            .child(el().key("header-btn").size(200.0, 50.0).on_press(|s: &mut Sheet| s.taps += 1))
            .child(
                col().key("list")
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..15).map(|i| {
                        el().key(format!("item{i}")).w_full().h(40.0).on_press(|s: &mut Sheet| s.taps += 1)
                    })),
            )
    }
    let mut rt = Runtime::new(Sheet::default(), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    let list = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("list")).unwrap().id;

    // Vertical swipe on item inside inner vertical scroll pans the list first.
    rt.touch(1, TouchPhase::Started, 100.0, 150.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 90.0, 0.02);
    rt.touch(1, TouchPhase::Ended, 100.0, 90.0, 0.04);
    rt.frame(1.0 / 60.0);
    assert!(rt.scroll.scrolls[&list].offset >= 50.0);
    assert!(rt.state.drags.is_empty());

    // Vertical swipe on header button outside the inner scroll claims the sheet.
    rt.touch(2, TouchPhase::Started, 100.0, 25.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 100.0, 85.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 100.0, 85.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drags.first(), Some(&Phase::Down));
    assert_eq!(rt.state.drags.last(), Some(&Phase::Up));
    assert_eq!(rt.state.taps, 0);
}

#[test]
fn touch_can_claim_from_text_input_and_selectable_text() {
    struct TouchText {
        drags: Vec<Phase>,
        edit: crate::TextEdit,
    }
    fn view(s: &TouchText, _: &mut crate::Cx<TouchText>) -> El {
        col().key("pager")
            .size(200.0, 120.0)
            .on_drag(|s: &mut TouchText, d: &mut Drag, _| s.drags.push(d.phase))
            .claims_drag_axis(true)
            .child(
                text_input(&s.edit, crate::TextStyle::new(14.0, 400.0))
                    .key("field")
                    .label("field")
                    .size(200.0, 50.0)
                    .on_edit(|s: &mut TouchText| &mut s.edit),
            )
            .child(
                text("selectable words")
                    .key("copy")
                    .font(crate::TextStyle::new(14.0, 400.0))
                    .size(200.0, 50.0)
                    .selectable(true),
            )
    }
    let mut rt = Runtime::new(
        TouchText { drags: Vec::new(), edit: crate::TextEdit::new("hello") },
        view,
        (200.0, 120.0),
        Env::default(),
    );
    rt.frame(0.0);

    // Horizontal touch swipe over text_input claims pager and does not focus the field.
    rt.touch(1, TouchPhase::Started, 20.0, 25.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 80.0, 25.0, 0.02);
    rt.touch(1, TouchPhase::Ended, 80.0, 25.0, 0.04);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drags.first(), Some(&Phase::Down));
    assert_eq!(rt.state.drags.last(), Some(&Phase::Up));
    assert_eq!(rt.focused_key(), None, "claimed touch swipe over text_input must not focus it");

    // Horizontal touch swipe over selectable text claims pager.
    rt.state.drags.clear();
    rt.touch(2, TouchPhase::Started, 20.0, 75.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 80.0, 75.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 80.0, 75.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drags.first(), Some(&Phase::Down));
    assert_eq!(rt.state.drags.last(), Some(&Phase::Up));
}

// ── Non-vacuous memo reuse test ──────────────────────────────────────────────

#[test]
fn memo_reuse_updates_when_claims_drag_axis_changes() {
    #[derive(Default)]
    struct MemoClaim {
        axis: Option<bool>,
        drags: Vec<(Phase, bool)>,
        taps: u32,
    }
    fn memo_view(s: &MemoClaim, _: &mut crate::Cx<MemoClaim>) -> El {
        let axis = s.axis;
        // Build on_drag once inside the memo so its Rc matches built.root.handlers.on_drag, and
        // attach only claims_drag_axis on the memo placeholder so memo_reuse::same_handlers reaches
        // the claims_drag_axis comparison when `axis` flips while the memo version stays constant.
        let mut pager = memo("pager", 0u32, || {
            row().size(200.0, 120.0)
                .on_drag(|s: &mut MemoClaim, d: &mut Drag, _| s.drags.push((d.phase, d.cancelled())))
                .child(el().key("card").size(200.0, 120.0).on_press(|s: &mut MemoClaim| s.taps += 1))
        })
        .key("pager");
        if let Some(horizontal) = axis {
            pager = pager.claims_drag_axis(horizontal);
        }
        pager
    }
    let mut rt = Runtime::new(MemoClaim::default(), memo_view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Initially axis = None: horizontal mouse drag on card does not claim.
    rt.pointer_move(20.0, 40.0);
    rt.pointer_down(20.0, 40.0);
    rt.pointer_move(80.0, 40.0);
    rt.pointer_up(80.0, 40.0);
    rt.frame(0.0);
    assert!(rt.state.drags.is_empty());
    assert_eq!(rt.state.taps, 1);

    // 2. Flip to Some(true) without bumping memo version: horizontal drag must now claim.
    rt.update(|s, _| s.axis = Some(true));
    rt.frame(0.0);
    rt.pointer_move(20.0, 40.0);
    rt.pointer_down(20.0, 40.0);
    rt.pointer_move(80.0, 40.0);
    rt.pointer_up(80.0, 40.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, false), (Phase::Move, false), (Phase::Up, false)]);
    assert_eq!(rt.state.taps, 1);

    // 3. Flip to Some(false) without bumping memo version: vertical drag claims, horizontal does not.
    rt.state.drags.clear();
    rt.update(|s, _| s.axis = Some(false));
    rt.frame(0.0);
    rt.pointer_move(20.0, 40.0);
    rt.pointer_down(20.0, 40.0);
    rt.pointer_move(80.0, 40.0);
    rt.pointer_up(80.0, 40.0);
    rt.frame(0.0);
    assert!(rt.state.drags.is_empty(), "after flipping to vertical, horizontal drag must not claim");
    assert_eq!(rt.state.taps, 2);

    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(20.0, 90.0);
    rt.pointer_up(20.0, 90.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, false), (Phase::Move, false), (Phase::Up, false)]);
    assert_eq!(rt.state.taps, 2);
}

#[test]
fn claims_drag_axis_ratio_lets_shallow_diagonal_swipes_scroll_and_governs_mouse() {
    let h_node = NodeId(1);
    let c = ClaimCandidates {
        horizontal: Some(ClaimAxis { node: h_node, threshold: 4.0, ratio: 1.5 }),
        vertical: None,
    };
    let mut state = DragClaim::Unchecked;
    let _ = step_claim(&mut state, ClaimEvent::Discover(c));
    assert!(step_claim(&mut state, ClaimEvent::Move { dx: 12.0, dy: 10.0 }).is_empty());
    assert_eq!(state, DragClaim::Settled, "1.2 < 1.5 yields once across-axis crosses threshold");

    let mut state = DragClaim::Unchecked;
    let _ = step_claim(&mut state, ClaimEvent::Discover(c));
    let eff: Vec<_> = step_claim(&mut state, ClaimEvent::Move { dx: 15.0, dy: 10.0 }).into_iter().collect();
    assert_eq!(eff, vec![ClaimEffect::Claim { node: h_node, horizontal: true }]);

    assert_eq!(el().claims_drag_axis_ratio(0.5).handlers.claims_drag_axis_ratio, Some(1.0));
    assert_eq!(el().claims_drag_axis_ratio(f32::NAN).handlers.claims_drag_axis_ratio, Some(1.0));
    assert_eq!(el().claims_drag_axis_ratio(f32::INFINITY).handlers.claims_drag_axis_ratio, Some(f32::INFINITY));

    #[derive(Default)]
    struct DrawerState {
        pressable: bool,
        drags: Vec<(Phase, bool)>,
    }
    fn view(s: &DrawerState, _: &mut crate::Cx<DrawerState>) -> El {
        let pressable = s.pressable;
        row().key("drawer")
            .size(200.0, 200.0)
            .on_drag(|s: &mut DrawerState, d: &mut Drag, _| s.drags.push((d.phase, d.cancelled())))
            .claims_drag_axis(true)
            .claims_drag_axis_ratio(1.5)
            .child(
                col().key("vlist")
                    .size(200.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..20).map(move |i| {
                        let r = el().key(format!("row{i}")).w_full().h(40.0);
                        if pressable { r.on_press(|_: &mut DrawerState| {}) } else { r }
                    })),
            )
    }

    for pressable in [true, false] {
        let mut rt = Runtime::new(DrawerState { pressable, drags: Vec::new() }, view, (200.0, 200.0), Env::default());
        rt.frame(0.0);
        let vlist = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("vlist")).unwrap().id;

        // ~50 deg from vertical (|dx| = 24, |dy| = 20, ratio 1.2 < 1.5): vertical list pans.
        rt.touch(1, TouchPhase::Started, 80.0, 120.0, 0.0);
        rt.touch(1, TouchPhase::Moved, 104.0, 100.0, 0.02);
        rt.touch(1, TouchPhase::Ended, 104.0, 100.0, 0.04);
        rt.frame(1.0 / 60.0);
        assert!(rt.scroll.scrolls[&vlist].offset > 0.0, "pressable={pressable}: diagonal swipe must scroll");
        assert!(!rt.state.drags.iter().any(|&(p, _)| p == Phase::Move), "pressable={pressable}: drawer must not drag");

        // Steeper horizontal swipe (|dx| = 36, |dy| = 20, ratio 1.8 >= 1.5): drawer claims.
        let mut rt2 = Runtime::new(DrawerState { pressable, drags: Vec::new() }, view, (200.0, 200.0), Env::default());
        rt2.frame(0.0);
        let vlist2 = rt2.tree.iter_nodes().find(|n| n.key.as_deref() == Some("vlist")).unwrap().id;
        rt2.touch(2, TouchPhase::Started, 80.0, 120.0, 0.0);
        rt2.touch(2, TouchPhase::Moved, 116.0, 100.0, 0.02);
        rt2.touch(2, TouchPhase::Ended, 116.0, 100.0, 0.04);
        rt2.frame(1.0 / 60.0);
        assert_eq!(rt2.scroll.scrolls[&vlist2].offset, 0.0, "pressable={pressable}: claimed swipe must not scroll");
        assert!(rt2.state.drags.iter().any(|&(p, c)| p == Phase::Move && !c), "pressable={pressable}: drawer must drag");
    }
}
