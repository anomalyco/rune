//! Unit tests for zero-shift (`delta == 0`) `VersionedShapeSlot` splicing under tree-order
//! reordering (`paint_order`, `sticky`, `.raise()`, lifted anchors) and open layers.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use crate::render::Instance;
use crate::{Align, Color, Cx, Cycle, El, Env, Runtime, ScrollSpec, Side, col, el, icon, row};

pub(super) const DT: f64 = 1.0 / 60.0;
pub(super) const BG: Color = Color {
    r: 0.08,
    g: 0.10,
    b: 0.14,
    a: 1.0,
};
pub(super) const SIBLING: Color = Color {
    r: 0.16,
    g: 0.20,
    b: 0.28,
    a: 1.0,
};
pub(super) const BAR_A: Color = Color {
    r: 0.20,
    g: 0.75,
    b: 0.45,
    a: 1.0,
};
pub(super) const BAR_B: Color = Color {
    r: 0.90,
    g: 0.35,
    b: 0.20,
    a: 1.0,
};
pub(super) const CYCLE_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];

static TEST_SPINNER: crate::Icon = crate::Icon {
    name: "shape-patch-test-spinner",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn node_idx_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

pub(super) fn assert_instances_bit_identical<S: 'static>(
    actual: &Runtime<S>,
    expected: &Runtime<S>,
    label: &str,
) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&actual.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&expected.core().instances),
        "{label}: instances differ (actual len={}, expected len={})",
        actual.core().instances.len(),
        expected.core().instances.len(),
    );
    assert_eq!(
        actual.core().marks,
        expected.core().marks,
        "{label}: marks differ"
    );
}

#[test]
fn loop_step_zero_shift_shape_splice_succeeds_under_paint_order_sticky_raise_and_lifted_anchor() {
    struct State {
        rev: Rc<Cell<u64>>,
        extra_bar: Rc<Cell<bool>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rev_a = Rc::clone(&s.rev);
        let extra_a = Rc::clone(&s.extra_bar);
        let rev_b = Rc::clone(&s.rev);
        let popover = el().key("popover").size(64.0, 18.0).fill(SIBLING).anchored(
            "anchor-target",
            Side::Bottom,
            Align::Start,
            2.0,
        );
        let scroller = col()
            .key("scroller")
            .size(160.0, 40.0)
            .scroll(ScrollSpec::default())
            .child(
                el().key("sticky-hdr")
                    .size(160.0, 14.0)
                    .fill(SIBLING)
                    .sticky_top(0.0),
            )
            .child(el().key("row-1").size(160.0, 28.0).fill(BG))
            .child(el().key("row-2").size(160.0, 28.0).fill(SIBLING));
        let toast = el()
            .key("raised-toast")
            .absolute(180.0, 8.0)
            .size(60.0, 20.0)
            .fill(BAR_B)
            .raise();
        let chart = el().key("bars").size(120.0, 24.0).shape_with_rev(
            Rc::clone(&s.rev),
            move |[_w, h], _, sh| {
                let r = rev_a.get() as f32;
                let sh = sh
                    .rect([0.0, 0.0, 14.0 + r * 6.0, h], BAR_A)
                    .rect([48.0, 0.0, 12.0 + r * 4.0, h], BAR_B);
                if extra_a.get() {
                    sh.rect([96.0, 0.0, 10.0, h], BAR_A)
                } else {
                    sh
                }
            },
        );
        let ordered_chart = el()
            .key("ordered-bars")
            .size(100.0, 16.0)
            .paint_order(2)
            .shape_with_rev(Rc::clone(&s.rev), move |[_w, h], _, sh| {
                let r = rev_b.get() as f32;
                sh.rect([2.0, 2.0, 10.0 + r * 5.0, h - 4.0], BAR_A)
                    .rect([40.0, 2.0, 8.0 + r * 3.0, h - 4.0], BAR_B)
            });

        col()
            .key("root")
            .size(280.0, 160.0)
            .fill(BG)
            .child(el().key("pop-host").child(popover))
            .child(
                row()
                    .key("chrome")
                    .paint_order(1)
                    .size(260.0, 24.0)
                    .gap(8.0)
                    .child(
                        icon(&TEST_SPINNER, 16.0)
                            .key("spin")
                            .color(Color::WHITE)
                            .looping(rune_motion::LoopSpec::rotation(1.0)),
                    )
                    .child(chart),
            )
            .child(ordered_chart)
            .child(scroller)
            .child(toast)
            .child(el().key("anchor-target").size(64.0, 18.0).fill(SIBLING))
    }

    let make = || {
        let rev = Rc::new(Cell::new(0u64));
        let extra_bar = Rc::new(Cell::new(false));
        let mut rt = Runtime::new(
            State {
                rev: Rc::clone(&rev),
                extra_bar: Rc::clone(&extra_bar),
            },
            view,
            (280.0, 160.0),
            Env::new(true, 1.0),
        );
        rt.core_mut().track_marks = true;
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        (rt, rev, extra_bar)
    };

    // 1. Confirm all four tree-order triggers are active simultaneously.
    let (mut checked, rev_c, _) = make();
    assert!(checked.core().tree.has_paint_order);
    assert!(checked.core().tree.has_sticky);
    assert!(checked.core().tree.has_raise);
    assert!(checked.core().paint.has_lifted_anchors());
    assert!(checked.core().paint.fast.or_init().last_build_tree_order);

    // Virtual-clock `loop_step_checked` matches ordinary paint bit-for-bit.
    rev_c.set(1);
    assert_eq!(
        checked.core_mut().loop_step_checked(DT),
        Err("checked against an ordinary frame"),
        "zero-shift splice under paint_order+sticky+raise+lifted must run on loop_step"
    );
    checked.frame(DT);
    assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)));

    // 2. Real `loop_step` splices both charts in place, preserves paint_count/build_gen, and
    //    matches an independent ordinary runtime byte-for-byte.
    let (mut fast, rev_f, extra_f) = make();
    let (mut ordinary, rev_o, _) = make();
    fast.core_mut().wall_start = Some(crate::time::now());
    let paints0 = fast.core().paint_count();
    let build_gen0 = fast.core().tree.build_gen;

    rev_f.set(1);
    rev_o.set(1);
    let patched = fast
        .core_mut()
        .loop_step(DT)
        .expect("zero-shift shape splice under tree_order must succeed");
    assert_eq!(fast.core().tree.build_gen, build_gen0);
    assert_eq!(fast.core().paint_count(), paints0);
    assert!(!fast.core().has_dirty_versioned_shape());
    assert_eq!(
        patched.len(),
        5,
        "1 spinner glyph + 2 bars + 2 ordered bars"
    );

    ordinary.core_mut().set_loop_check_clock(fast.core().clock);
    ordinary.frame(DT);
    assert_instances_bit_identical(&fast, &ordinary, "tree_order loop_step splice rev 1");

    // Subsequent ordinary frame with strict PaintKeep verification reports 0 mismatches.
    fast.set_paint_keep_strict(true);
    fast.frame(DT);
    assert_eq!(fast.paint_keep_mismatches(), 0);

    // 3. Length-changing rev bump (`delta != 0`) still declines atomically.
    let before = fast.core().instances.clone();
    extra_f.set(true);
    rev_f.set(2);
    assert_eq!(
        fast.core_mut().loop_step(DT),
        Err("versioned shape changed"),
        "shifting shape update under tree_order must fall back to full build"
    );
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&fast.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&before),
        "declined shifting splice must not mutate instances"
    );
}

#[test]
fn loop_step_zero_shift_shape_splice_inside_open_layer_and_rejects_hazards() {
    #[derive(Clone, Copy)]
    enum Case {
        OpacityWithSibling,
        OpacityDirectMulti,
        NestedRoundedLayer,
        FoldedSingleOpacity,
        WrappedSingleCutout,
        InsideRaise,
        InsideLiftedAnchor,
        InsideOpacityCycle,
        InsideBlur,
        InsideRotate,
    }

    struct State {
        case: Case,
        rev: Rc<Cell<u64>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rev = Rc::clone(&s.rev);
        let single_bar = matches!(
            s.case,
            Case::FoldedSingleOpacity | Case::WrappedSingleCutout
        );
        // Overlap the two bars in OpacityDirectMulti so disjoint translucent folding keeps KIND_LAYER.
        let second_x = if matches!(s.case, Case::OpacityDirectMulti) { 10.0 } else { 44.0 };
        let chart = el().key("chart").size(100.0, 24.0).shape_with_rev(
            Rc::clone(&s.rev),
            move |[_w, h], _, sh| {
                let r = rev.get() as f32;
                let sh = sh.rect([2.0, 2.0, 14.0 + r * 6.0, h - 4.0], BAR_A);
                if single_bar {
                    sh
                } else {
                    sh.rect([second_x, 2.0, 12.0 + r * 4.0, h - 4.0], BAR_B)
                }
            },
        );
        let wrapped = match s.case {
            Case::OpacityWithSibling => col()
                .key("wrap")
                .size(120.0, 36.0)
                .fill(SIBLING)
                .opacity(0.6)
                .child(chart),
            Case::OpacityDirectMulti => col()
                .key("wrap")
                .size(120.0, 36.0)
                .opacity(0.6)
                .child(chart),
            Case::NestedRoundedLayer => col()
                .key("outer-round")
                .size(120.0, 36.0)
                .clip_rounded(10.0)
                .child(
                    col()
                        .key("inner-round")
                        .size(120.0, 36.0)
                        .clip_rounded(4.0)
                        .fill(SIBLING)
                        .child(chart),
                ),
            Case::FoldedSingleOpacity => col()
                .key("wrap")
                .size(120.0, 36.0)
                .opacity(0.6)
                .child(chart),
            Case::WrappedSingleCutout => col()
                .key("wrap")
                .size(120.0, 36.0)
                .cutout_circle([60.0, 18.0], 2.0, 4.0)
                .child(chart),
            Case::InsideRaise => col()
                .key("wrap")
                .size(120.0, 36.0)
                .fill(SIBLING)
                .raise()
                .child(chart),
            Case::InsideLiftedAnchor => col()
                .key("wrap")
                .size(120.0, 36.0)
                .fill(SIBLING)
                .anchored("anchor-target", Side::Bottom, Align::Start, 2.0)
                .child(chart),
            Case::InsideOpacityCycle => col()
                .key("wrap")
                .size(120.0, 36.0)
                .fill(SIBLING)
                .a11y_hidden()
                .cycle(Cycle {
                    period: 1.0,
                    phase: 0.0,
                    stops: CYCLE_STOPS,
                    still: 0.6,
                    fps: Cycle::DISPLAY_RATE,
                })
                .child(chart),
            Case::InsideBlur => col()
                .key("wrap")
                .size(120.0, 36.0)
                .fill(SIBLING)
                .blur(2.0)
                .child(chart),
            Case::InsideRotate => col()
                .key("wrap")
                .size(120.0, 36.0)
                .fill(SIBLING)
                .rotate(0.25)
                .child(chart),
        };

        col()
            .key("root")
            .size(200.0, 120.0)
            .fill(BG)
            .child(
                icon(&TEST_SPINNER, 16.0)
                    .key("spin")
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(1.0)),
            )
            .child(wrapped)
            .child(el().key("anchor-target").size(60.0, 18.0).fill(SIBLING))
    }

    let make = |case: Case| {
        let rev = Rc::new(Cell::new(0u64));
        let mut rt = Runtime::new(
            State {
                case,
                rev: Rc::clone(&rev),
            },
            view,
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.core_mut().track_marks = true;
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        (rt, rev)
    };

    // Allowed open-layer cases: must splice bit-identically on `loop_step` and `loop_step_checked`.
    for (case, label) in [
        (Case::OpacityWithSibling, "opacity_with_sibling"),
        (Case::OpacityDirectMulti, "opacity_direct_multi"),
        (Case::NestedRoundedLayer, "nested_rounded_layer"),
    ] {
        let (mut checked, rev_c) = make(case);
        assert!(
            checked
                .core()
                .instances
                .iter()
                .any(|q| q.kind() == Some(crate::render::Kind::Layer)),
            "{label}: test scene must emit KIND_LAYER"
        );
        let chart_id = checked.core().tree.node(node_idx_of(&checked, "chart")).id;
        assert!(
            checked.core().paint.fast.or_init().shape_slots[&chart_id].in_open_layer,
            "{label}: chart slot must record in_open_layer == true"
        );
        rev_c.set(1);
        assert_eq!(
            checked.core_mut().loop_step_checked(DT),
            Err("checked against an ordinary frame"),
            "{label}: must pass loop_step_checked"
        );
        checked.frame(DT);
        assert_eq!(
            checked.core_mut().loop_checked(),
            Some((0, 0.0)),
            "{label}: loop_step prediction must match ordinary paint bit-for-bit"
        );

        let (mut fast, rev_f) = make(case);
        let (mut ordinary, rev_o) = make(case);
        fast.core_mut().wall_start = Some(crate::time::now());
        let paints0 = fast.core().paint_count();
        let build0 = fast.core().tree.build_gen;
        rev_f.set(1);
        rev_o.set(1);
        let patched = fast
            .core_mut()
            .loop_step(DT)
            .unwrap_or_else(|e| panic!("{label}: expected loop_step splice, got Err({e:?})"));
        assert_eq!(fast.core().tree.build_gen, build0, "{label}: skipped build");
        assert_eq!(
            fast.core().paint_count(),
            paints0,
            "{label}: preserved paint_count"
        );
        assert_eq!(patched.len(), 3, "{label}: 1 spinner + 2 spliced bars");
        ordinary.core_mut().set_loop_check_clock(fast.core().clock);
        ordinary.frame(DT);
        assert_instances_bit_identical(&fast, &ordinary, label);
    }

    // Disallowed hazard cases: must fail closed with `Err("versioned shape changed")` and zero mutation.
    for (case, label) in [
        (Case::FoldedSingleOpacity, "folded_single_opacity"),
        (Case::WrappedSingleCutout, "wrapped_single_cutout"),
        (Case::InsideRaise, "inside_raise"),
        (Case::InsideLiftedAnchor, "inside_lifted_anchor"),
        (Case::InsideOpacityCycle, "inside_opacity_cycle"),
        (Case::InsideBlur, "inside_blur"),
        (Case::InsideRotate, "inside_rotate"),
    ] {
        let (mut rt, rev) = make(case);
        match case {
            Case::FoldedSingleOpacity => {
                let chart_idx = node_idx_of(&rt, "chart");
                assert!(
                    !rt.core()
                        .instances
                        .iter()
                        .any(|q| q.kind() == Some(crate::render::Kind::Layer)),
                    "{label}: single-primitive opacity layer must fold during build"
                );
                assert!(
                    !rt.core().paint.keep.or_init().recs[chart_idx].keep(),
                    "{label}: folded single-primitive chart must have rec.keep == false"
                );
            }
            Case::WrappedSingleCutout => {
                let chart_idx = node_idx_of(&rt, "chart");
                let rec = rt.core().paint.keep.or_init().recs[chart_idx];
                let slot = rt.core().paint.fast.or_init().shape_slots[&rec.id];
                let start = (rec.inst_start + slot.rel_inst[0]) as usize;
                let end = (rec.inst_start + slot.rel_inst[1]) as usize;
                assert!(
                    rec.keep(),
                    "{label}: cutout-wrapped chart must keep rec.keep == true"
                );
                assert_eq!(end - start, 1, "{label}: expected 1-primitive chart");
                assert_eq!(rt.core().instances[start - 1].kind(), Some(crate::render::Kind::Layer));
                assert_eq!(rt.core().instances[end].kind(), Some(crate::render::Kind::LayerEnd));
            }
            Case::InsideRaise | Case::InsideLiftedAnchor => {
                let chart_idx = node_idx_of(&rt, "chart");
                let chart_id = rt.core().tree.node(chart_idx).id;
                assert!(
                    !rt.core().paint.keep.or_init().recs[chart_idx].keep(),
                    "{label}: Pass-1 lifted chart must have rec.keep == false"
                );
                assert!(
                    !rt.core().paint.fast.or_init().shape_slots.contains_key(&chart_id),
                    "{label}: Pass-1 lifted chart must not populate shape_slots"
                );
            }
            _ => {}
        }
        rt.core_mut().wall_start = Some(crate::time::now());
        let before = rt.core().instances.clone();
        rev.set(1);
        assert_eq!(
            rt.core_mut().loop_step(DT),
            Err("versioned shape changed"),
            "{label}: hazard must refuse loop_step shape splice"
        );
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&rt.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&before),
            "{label}: declined splice must not mutate instances"
        );
    }
}

#[test]
fn loop_step_recycles_staged_shape_spares_and_restores_on_decline_and_rest() {
    use std::cell::RefCell;

    use crate::Shape;
    use crate::el::PassiveShapeMode;
    use crate::runtime::RuntimeCore;

    struct State {
        rev: Rc<Cell<u64>>,
        extra_bar: Rc<Cell<bool>>,
        show_chart: bool,
        builds: Rc<Cell<usize>>,
        seen_in_caps: Rc<RefCell<Vec<usize>>>,
        seen_ops_ptrs: Rc<RefCell<Vec<usize>>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rev = Rc::clone(&s.rev);
        let extra_bar = Rc::clone(&s.extra_bar);
        let builds = Rc::clone(&s.builds);
        let seen_in_caps = Rc::clone(&s.seen_in_caps);
        let seen_ops_ptrs = Rc::clone(&s.seen_ops_ptrs);
        let mut root = col().key("root").size(200.0, 80.0).gap(8.0).child(
            icon(&TEST_SPINNER, 16.0)
                .key("spin")
                .color(Color::WHITE)
                .looping(rune_motion::LoopSpec::rotation(1.0)),
        );
        if s.show_chart {
            root = root.child(el().key("chart").size(120.0, 24.0).shape_with_rev(
                Rc::clone(&rev),
                move |[_w, h], _, mut sh| {
                    builds.set(builds.get() + 1);
                    seen_in_caps.borrow_mut().push(sh.ops.capacity());
                    if sh.ops.capacity() < 32 {
                        sh = Shape::with_capacity(32);
                    }
                    seen_ops_ptrs.borrow_mut().push(sh.ops.as_ptr() as usize);
                    let r = rev.get() as f32;
                    let sh = sh
                        .rect([0.0, 0.0, 12.0 + r * 4.0, h], BAR_A)
                        .rect([50.0, 0.0, 14.0 + r * 2.0, h], BAR_B);
                    if extra_bar.get() {
                        sh.rect([90.0, 0.0, 8.0, h], BAR_A)
                    } else {
                        sh
                    }
                },
            ));
        }
        root
    }

    let rev = Rc::new(Cell::new(0u64));
    let extra_bar = Rc::new(Cell::new(false));
    let builds = Rc::new(Cell::new(0usize));
    let seen_in_caps = Rc::new(RefCell::new(Vec::new()));
    let seen_ops_ptrs = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        State {
            rev: Rc::clone(&rev),
            extra_bar: Rc::clone(&extra_bar),
            show_chart: true,
            builds: Rc::clone(&builds),
            seen_in_caps: Rc::clone(&seen_in_caps),
            seen_ops_ptrs: Rc::clone(&seen_ops_ptrs),
        },
        view,
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    rt.core_mut().wall_start = Some(crate::time::now());
    let chart_id = rt.core().tree.node(node_idx_of(&rt, "chart")).id;
    let ptr_a = seen_ops_ptrs.borrow()[0];

    // Step 1 allocates buffer B for staging and stores evicted buffer A in staged_shape_spares.
    rev.set(1);
    rt.core_mut().loop_step(DT).expect("step 1 splice");
    let ptr_b = seen_ops_ptrs.borrow()[1];
    assert_eq!(seen_in_caps.borrow()[1], 0);
    assert!(
        rt.core()
            .paint
            .fast
            .or_init()
            .staged_shape_spares
            .get(&chart_id)
            .is_some_and(|sp| sp.is_empty() && sp.ops.as_ptr() as usize == ptr_a),
        "evicted buffer A must be cleared and stored as spare"
    );

    // Steps 2 and 3 ping-pong cleanly between buffer A and buffer B without reallocating ops.
    rev.set(2);
    rt.core_mut().loop_step(DT).expect("step 2 splice");
    assert!(seen_in_caps.borrow()[2] >= 32);
    assert_eq!(seen_ops_ptrs.borrow()[2], ptr_a);

    rev.set(3);
    rt.core_mut().loop_step(DT).expect("step 3 splice");
    assert!(seen_in_caps.borrow()[3] >= 32);
    assert_eq!(seen_ops_ptrs.borrow()[3], ptr_b);

    // Declined speculative splice (arity change) leaves ShapeBuilder::cached at rev 3 and returns
    // the cleared spare (buffer A) to staged_shape_spares.
    extra_bar.set(true);
    rev.set(4);
    assert_eq!(
        rt.core_mut().loop_step(DT),
        Err("versioned shape changed"),
        "arity change must decline loop_step splice"
    );
    assert_eq!(seen_ops_ptrs.borrow()[4], ptr_a);
    let spare_rc_bytes = {
        let fast = rt.core().paint.fast.or_init();
        let spare = fast
            .staged_shape_spares
            .get(&chart_id)
            .expect("declined splice must return staged spare to pool");
        assert!(spare.is_empty(), "returned spare must be cleared");
        assert_eq!(spare.ops.as_ptr() as usize, ptr_a);
        spare.retained_bytes()
    };
    let builds_after_decline = builds.get();
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| {
            r.frame(DT);
        },
    );
    assert_eq!(
        builds.get(),
        builds_after_decline,
        "Hold pass after declined splice must still hit rev-3 ShapeBuilder cache"
    );

    // trim_unused clears and shrinks staged_shape_spares and drops its retained_bytes count.
    let bytes_before_trim = rt.core().paint.fast.or_init().retained_bytes();
    assert!(bytes_before_trim >= spare_rc_bytes);
    rt.core_mut().trim_unused();
    {
        let fast = rt.core().paint.fast.or_init();
        assert!(fast.staged_shape_spares.is_empty());
        assert_eq!(fast.staged_shape_spares.capacity(), 0);
        assert!(
            fast.retained_bytes() <= bytes_before_trim.saturating_sub(spare_rc_bytes),
            "retained_bytes must stop counting cleared staged shape spares"
        );
    }

    // Re-seed a spare, verify loop_step_checked returns it cleared without advancing cached rev,
    // and verify unmounting prunes it via prune_versioned_shape_slots.
    extra_bar.set(false);
    rt.frame(DT);
    rev.set(5);
    rt.core_mut().loop_step(DT).expect("re-seed splice");
    let seeded_ptr = rt
        .core()
        .paint
        .fast
        .or_init()
        .staged_shape_spares
        .get(&chart_id)
        .expect("re-seeded spare")
        .ops
        .as_ptr() as usize;
    rev.set(6);
    rt.core_mut().wall_start = None;
    assert_eq!(
        rt.core_mut().loop_step_checked(DT),
        Err("checked against an ordinary frame")
    );
    assert!(
        rt.core()
            .paint
            .fast
            .or_init()
            .staged_shape_spares
            .get(&chart_id)
            .is_some_and(|sp| sp.is_empty() && sp.ops.as_ptr() as usize == seeded_ptr),
        "loop_step_checked prediction discard must return cleared spare to pool"
    );
    rt.frame(DT);
    assert_eq!(rt.core_mut().loop_checked(), Some((0, 0.0)));
    rt.update(|s, tx| {
        tx.instant();
        s.show_chart = false;
    });
    rt.frame(DT);
    assert!(
        rt.core().paint.fast.or_init().staged_shape_spares.is_empty(),
        "unmounting versioned shape must prune its staged spare"
    );
}

#[test]
fn delta_splice_skips_dead_and_unrecorded_overflow_recs() {
    use rune_motion::NodeId;
    use rune_runtime_paint::runtime::paint::keep::{INST_LEN_OVERFLOW, PaintRec, RANGE_GLYPHS};

    use crate::el::PassiveShapeMode;
    use crate::runtime::RuntimeCore;
    use crate::{Spring, region};

    struct State {
        rev: Rc<Cell<u64>>,
        extra_bar: Rc<Cell<bool>>,
        show_parked: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rev = Rc::clone(&s.rev);
        let extra = Rc::clone(&s.extra_bar);
        let mut root = col()
            .key("root")
            .size(200.0, 100.0)
            .fill(BG)
            .motion(Spring::NONE);
        if s.show_parked {
            root = root.child(region("parked-box", || {
                col()
                    .key("parked-inner")
                    .child(el().key("parked-leaf").size(10.0, 10.0).fill(SIBLING))
            }));
        }
        root.child(el().key("chart").size(120.0, 24.0).shape_with_rev(
            Rc::clone(&s.rev),
            move |[_w, h], _, sh| {
                let _ = rev.get();
                let sh = sh
                    .rect([0.0, 0.0, 12.0, h], BAR_A)
                    .rect([48.0, 0.0, 10.0, h], BAR_B);
                if extra.get() {
                    sh.rect([96.0, 0.0, 8.0, h], BAR_A)
                } else {
                    sh
                }
            },
        ))
        .child(el().key("live-unrec").size(10.0, 10.0))
        .child(el().key("tail").size(20.0, 14.0).fill(SIBLING))
    }

    let rev = Rc::new(Cell::new(0u64));
    let extra = Rc::new(Cell::new(false));
    let mut rt = Runtime::new(
        State {
            rev: Rc::clone(&rev),
            extra_bar: Rc::clone(&extra),
            show_parked: true,
        },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Park the region so the slot table retains at least one dead (`!is_alive`) slot.
    rt.update(|s, tx| {
        s.show_parked = false;
        tx.instant();
    });
    rt.frame(DT);
    let dead_slot = (0..rt.core().tree.slot_cap())
        .find(|&s| !rt.core().tree.is_alive(s))
        .expect("expected a parked dead slot");
    let unrec_slot = node_idx_of(&rt, "live-unrec");
    let tail_slot = node_idx_of(&rt, "tail");

    // Stage a length-growing passive shape update (`delta = +1`, `old_len > 0`).
    extra.set(true);
    rev.set(1);
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| {
            r.frame(DT);
        },
    );

    // Inject synthetic stale `INST_LEN_OVERFLOW` entries pointing at sentinel `rec_extras` slots.
    let (tail_start_before, dead_extra, unrec_extra, sentinel_start) = {
        let k = rt.core_mut().paint.keep.or_insert();
        let tail_start = k.recs[tail_slot].inst_start;
        let dead_extra = k.rec_extras.len() as u32;
        k.rec_extras.push([99, 777]);
        let unrec_extra = k.rec_extras.len() as u32;
        k.rec_extras.push([88, 666]);
        let sentinel_start = tail_start.saturating_add(16);
        k.recs[dead_slot] = PaintRec {
            id: NodeId(4242),
            inst_start: sentinel_start,
            inst_len: INST_LEN_OVERFLOW,
            range_mask: RANGE_GLYPHS,
            extra_base_and_slot: PaintRec::pack_extra_base_and_slot(dead_extra, 0),
            ..PaintRec::default()
        };
        k.recs[unrec_slot] = PaintRec {
            id: NodeId(u64::MAX),
            inst_start: sentinel_start,
            inst_len: INST_LEN_OVERFLOW,
            range_mask: RANGE_GLYPHS,
            extra_base_and_slot: PaintRec::pack_extra_base_and_slot(unrec_extra, 0),
            ..PaintRec::default()
        };
        (tail_start, dead_extra as usize, unrec_extra as usize, sentinel_start)
    };

    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().last_repaint_spliced(), "growing shape update must splice in place");

    let k = rt.core().paint.keep.or_init();
    assert_eq!(k.recs[tail_slot].inst_start, tail_start_before + 1, "live trailing sibling must shift");
    assert_eq!(k.recs[dead_slot].inst_start, sentinel_start, "dead slot inst_start must stay untouched");
    assert_eq!(k.rec_extras[dead_extra], [99, 777], "dead slot must not mutate rec_extras");
    assert_eq!(k.recs[unrec_slot].inst_start, sentinel_start, "unrecorded slot inst_start must stay untouched");
    assert_eq!(k.rec_extras[unrec_extra], [88, 666], "unrecorded slot must not mutate rec_extras");
}
