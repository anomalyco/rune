//! Unit tests for zero-shift (`delta == 0`) `VersionedShapeSlot` splicing under tree-order
//! reordering (`paint_order`, `sticky`, `.raise()`, lifted anchors) and open layers.

use std::cell::Cell;
use std::rc::Rc;

use crate::el::PassiveShapeMode;
use crate::render::{Instance, KIND_LAYER, KIND_LAYER_END};
use crate::runtime::RuntimeCore;
use crate::{
    Align, Color, Cx, Cycle, DotCycle, DotCycleDot, El, Env, Runtime, ScrollSpec, Side, col, el,
    icon, row,
};

const DT: f64 = 1.0 / 60.0;
const BG: Color = Color {
    r: 0.08,
    g: 0.10,
    b: 0.14,
    a: 1.0,
};
const SIBLING: Color = Color {
    r: 0.16,
    g: 0.20,
    b: 0.28,
    a: 1.0,
};
const BAR_A: Color = Color {
    r: 0.20,
    g: 0.75,
    b: 0.45,
    a: 1.0,
};
const BAR_B: Color = Color {
    r: 0.90,
    g: 0.35,
    b: 0.20,
    a: 1.0,
};
const CYCLE_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];

static TEST_SPINNER: crate::Icon = crate::Icon {
    name: "shape-patch-test-spinner",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn node_idx_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn assert_instances_bit_identical<S: 'static>(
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
            .child(popover)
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
    assert!(checked.core().paint.fast.last_build_tree_order);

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
        let chart = el().key("chart").size(100.0, 24.0).shape_with_rev(
            Rc::clone(&s.rev),
            move |[_w, h], _, sh| {
                let r = rev.get() as f32;
                let sh = sh.rect([2.0, 2.0, 14.0 + r * 6.0, h - 4.0], BAR_A);
                if single_bar {
                    sh
                } else {
                    sh.rect([44.0, 2.0, 12.0 + r * 4.0, h - 4.0], BAR_B)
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
                .any(|q| q.params[1] == KIND_LAYER),
            "{label}: test scene must emit KIND_LAYER"
        );
        let chart_id = checked.core().tree.nodes[node_idx_of(&checked, "chart")].id;
        assert!(
            checked.core().paint.fast.shape_slots[&chart_id].in_open_layer,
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
                        .any(|q| q.params[1] == KIND_LAYER),
                    "{label}: single-primitive opacity layer must fold during build"
                );
                assert!(
                    !rt.core().paint.keep.recs[chart_idx].keep,
                    "{label}: folded single-primitive chart must have rec.keep == false"
                );
            }
            Case::WrappedSingleCutout => {
                let chart_idx = node_idx_of(&rt, "chart");
                let rec = rt.core().paint.keep.recs[chart_idx];
                let slot = rt.core().paint.fast.shape_slots[&rec.id];
                let start = (rec.inst[0] + slot.rel_inst[0]) as usize;
                let end = (rec.inst[0] + slot.rel_inst[1]) as usize;
                assert!(
                    rec.keep,
                    "{label}: cutout-wrapped chart must keep rec.keep == true"
                );
                assert_eq!(end - start, 1, "{label}: expected 1-primitive chart");
                assert_eq!(rt.core().instances[start - 1].params[1], KIND_LAYER);
                assert_eq!(rt.core().instances[end].params[1], KIND_LAYER_END);
            }
            Case::InsideRaise | Case::InsideLiftedAnchor => {
                let chart_idx = node_idx_of(&rt, "chart");
                let chart_id = rt.core().tree.nodes[chart_idx].id;
                assert!(
                    !rt.core().paint.keep.recs[chart_idx].keep,
                    "{label}: Pass-1 lifted chart must have rec.keep == false"
                );
                assert!(
                    !rt.core().paint.fast.shape_slots.contains_key(&chart_id),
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
fn quiet_repaint_splice_under_tree_order_splices_zero_shift_and_refuses_shifting() {
    struct State {
        rev: Rc<Cell<u64>>,
        extra_bar: Rc<Cell<bool>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rev = Rc::clone(&s.rev);
        let extra = Rc::clone(&s.extra_bar);
        col()
            .key("root")
            .size(200.0, 100.0)
            .fill(BG)
            .child(
                el().key("front")
                    .paint_order(1)
                    .size(40.0, 14.0)
                    .fill(SIBLING),
            )
            .child(
                el().key("toast")
                    .absolute(140.0, 4.0)
                    .size(40.0, 14.0)
                    .fill(BAR_B)
                    .raise(),
            )
            .child(el().key("chart").size(120.0, 24.0).shape_with_rev(
                Rc::clone(&s.rev),
                move |[_w, h], _, sh| {
                    let r = rev.get() as f32;
                    let sh = sh
                        .rect([0.0, 0.0, 12.0 + r * 6.0, h], BAR_A)
                        .rect([48.0, 0.0, 10.0 + r * 4.0, h], BAR_B);
                    if extra.get() {
                        sh.rect([96.0, 0.0, 8.0, h], BAR_A)
                    } else {
                        sh
                    }
                },
            ))
    }

    let make = || {
        let rev = Rc::new(Cell::new(0u64));
        let extra = Rc::new(Cell::new(false));
        let mut rt = Runtime::new(
            State {
                rev: Rc::clone(&rev),
                extra_bar: Rc::clone(&extra),
            },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.core_mut().set_paint_keep_force_copy(true);
        rt.frame(0.0);
        (rt, rev, extra)
    };

    let (mut rt, rev, extra) = make();
    assert!(rt.core().paint.fast.last_build_tree_order);
    assert!(rt.core().tree.has_raise);

    // 1. Zero-shift quiet promotion (`Hold` -> `Live`) splices in place under tree_order + raise.
    rev.set(1);
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| {
            r.frame(DT);
        },
    );
    let build_after_hold = rt.core().tree.build_gen;
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(
        rt.core().last_repaint_spliced(),
        "zero-shift quiet splice must succeed under tree_order + raise"
    );
    assert_eq!(rt.core().tree.build_gen, build_after_hold);

    let (mut fresh1, fresh1_rev, _) = make();
    fresh1_rev.set(1);
    fresh1.frame(DT);
    assert_instances_bit_identical(&rt, &fresh1, "quiet zero-shift splice under tree_order");

    // 2. Variable-arity (`delta != 0`) promotion of unlifted `chart` (`paint_order == 0`)
    //    splices cleanly in place under `last_build_tree_order` + `has_raise`, shifting later
    //    `PaintRec::inst` spans by emitted offset.
    extra.set(true);
    rev.set(2);
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| {
            r.frame(DT);
        },
    );
    let build_before_shift = rt.core().tree.build_gen;
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(
        rt.core().last_repaint_spliced(),
        "unlifted shifting quiet splice under tree_order + has_raise must splice in place"
    );
    assert_eq!(rt.core().tree.build_gen, build_before_shift);

    let (mut fresh2, fresh2_rev, fresh2_extra) = make();
    fresh2_extra.set(true);
    fresh2_rev.set(2);
    fresh2.frame(DT);
    assert_instances_bit_identical(&rt, &fresh2, "quiet shifting splice under tree_order");

    // Subsequent copy frame keeps shifted `PaintRec` spans bit-identical to fresh build.
    rt.frame(DT);
    assert_instances_bit_identical(&rt, &fresh2, "post-shift copy frame under tree_order");

    // 3. A raised / non-zero `paint_order` variable-arity shape leaf still declines to `build()`.
    fn raised_view(s: &State, _: &mut Cx<State>) -> El {
        let rev = Rc::clone(&s.rev);
        let extra = Rc::clone(&s.extra_bar);
        col()
            .key("root")
            .size(200.0, 100.0)
            .fill(BG)
            .child(
                el().key("chart-ordered")
                    .paint_order(1)
                    .size(120.0, 24.0)
                    .shape_with_rev(Rc::clone(&s.rev), move |[_w, h], _, sh| {
                        let sh = sh.rect([0.0, 0.0, 12.0 + rev.get() as f32 * 4.0, h], BAR_A);
                        if extra.get() { sh.rect([64.0, 0.0, 8.0, h], BAR_B) } else { sh }
                    }),
            )
    }
    let rev_r = Rc::new(Cell::new(0u64));
    let extra_r = Rc::new(Cell::new(false));
    let mut rt_r = Runtime::new(
        State { rev: Rc::clone(&rev_r), extra_bar: Rc::clone(&extra_r) },
        raised_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_r.core_mut().set_paint_keep_force_copy(true);
    rt_r.frame(0.0);
    extra_r.set(true);
    rev_r.set(1);
    let b0 = rt_r.core().tree.build_gen;
    assert!(rt_r.core_mut().repaint_dirty_versioned_shapes());
    assert!(!rt_r.core().last_repaint_spliced(), "non-zero paint_order leaf must decline shift");
    assert_eq!(rt_r.core().tree.build_gen, b0 + 1);
}

#[test]
fn quiet_repaint_shifting_splice_declines_with_kept_dot_cycles_without_underflow() {
    const DOTS: &[DotCycleDot] = &[DotCycleDot {
        x: 2.0,
        y: 2.0,
        size: 3.0,
        radius: 0.5,
        still: 0.5,
        cycle: Some(Cycle {
            period: 1.2,
            phase: 0.0,
            stops: CYCLE_STOPS,
            still: 0.5,
            fps: 30.0,
        }),
    }];
    struct State {
        rev: Rc<Cell<u64>>,
        extra_bar: Rc<Cell<bool>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rev = Rc::clone(&s.rev);
        let extra = Rc::clone(&s.extra_bar);
        col()
            .key("root")
            .size(180.0, 80.0)
            .fill(BG)
            .child(el().key("chart").size(120.0, 24.0).shape_with_rev(
                Rc::clone(&s.rev),
                move |[_w, h], _, sh| {
                    let r = rev.get() as f32;
                    let sh = sh
                        .rect([0.0, 0.0, 12.0 + r * 6.0, h], BAR_A)
                        .rect([48.0, 0.0, 10.0 + r * 4.0, h], BAR_B);
                    if extra.get() {
                        sh.rect([96.0, 0.0, 8.0, h], BAR_A)
                    } else {
                        sh
                    }
                },
            ))
            .child(
                col().key("dc-wrap").size(24.0, 24.0).child(
                    el().key("dc")
                        .size(16.0, 16.0)
                        .pixel_snap(false)
                        .dot_cycle(DotCycle {
                            view: 16.0,
                            color: Color::WHITE,
                            fps: 30.0,
                            dots: DOTS,
                            essential: false,
                        }),
                ),
            )
    }

    for native_ca in [false, true] {
        let rev = Rc::new(Cell::new(0u64));
        let extra = Rc::new(Cell::new(false));
        let mut rt = Runtime::new(
            State {
                rev: Rc::clone(&rev),
                extra_bar: Rc::clone(&extra),
            },
            view,
            (180.0, 80.0),
            Env::new(true, 1.0),
        );
        // Reduced motion keeps the GPU dot non-waking (`had_painted_loop == false`) while still
        // recording `KeptDotKind::Gpu`, isolating `!keep.dot_cycles.is_empty()` for both backends.
        rt.set_system_reduced_motion(!native_ca);
        rt.core_mut().paint.set_native_dot_cycles(native_ca);
        rt.core_mut().set_paint_keep_force_copy(true);
        rt.frame(0.0);
        assert!(!rt.core().paint.keep.dot_cycles.is_empty());
        assert!(!rt.core().paint.fast.had_painted_loop);

        // Zero-shift splice beside disjoint kept DotCycle succeeds cleanly.
        rev.set(1);
        assert!(rt.core_mut().repaint_dirty_versioned_shapes());
        assert!(
            rt.core().last_repaint_spliced(),
            "native_ca={native_ca}: zero-shift splice beside disjoint DotCycle must succeed"
        );

        // Shifting (+1) splice BEFORE disjoint kept DotCycle splices in place and shifts
        // `PaintKeep::dot_cycles` cleanly so subsequent `keep_copy_dot_cycles` has zero drift.
        extra.set(true);
        rev.set(2);
        assert!(rt.core_mut().repaint_dirty_versioned_shapes());
        assert!(
            rt.core().last_repaint_spliced(),
            "native_ca={native_ca}: shifting splice before disjoint DotCycle must splice in place"
        );
        let mut fresh = Runtime::new(
            State { rev: Rc::new(Cell::new(2u64)), extra_bar: Rc::new(Cell::new(true)) },
            view,
            (180.0, 80.0),
            Env::new(true, 1.0),
        );
        fresh.set_system_reduced_motion(!native_ca);
        fresh.core_mut().paint.set_native_dot_cycles(native_ca);
        fresh.core_mut().set_paint_keep_force_copy(true);
        fresh.frame(0.0);
        assert_instances_bit_identical(&rt, &fresh, "shifting splice before kept DotCycle");
        // Subsequent copy frame exercises `keep_copy_dot_cycles` without underflow or drift.
        rt.frame(DT);
        fresh.frame(DT);
        assert_instances_bit_identical(&rt, &fresh, "post-shift copy frame with kept DotCycle");
    }

    // Zero-length shape growing immediately AFTER a CA DotCycle (sharing `after_instance == base_end`)
    // must NOT shift the preceding CA candidate's `after_instance`.
    fn after_ca_view(s: &State, _: &mut Cx<State>) -> El {
        let extra = Rc::clone(&s.extra_bar);
        col()
            .key("root")
            .size(180.0, 80.0)
            .fill(BG)
            .child(
                el().key("dc-before")
                    .size(16.0, 16.0)
                    .pixel_snap(false)
                    .dot_cycle(DotCycle {
                        view: 16.0,
                        color: Color::WHITE,
                        fps: 30.0,
                        dots: DOTS,
                        essential: false,
                    }),
            )
            .child(el().key("zero-after").size(120.0, 24.0).shape_with_rev(
                Rc::clone(&s.rev),
                move |[_w, h], _, sh| {
                    if extra.get() {
                        sh.rect([40.0, 0.0, 12.0, h], BAR_A)
                    } else {
                        sh
                    }
                },
            ))
    }
    let rev_z = Rc::new(Cell::new(0u64));
    let extra_z = Rc::new(Cell::new(false));
    let mut rt_z = Runtime::new(
        State { rev: Rc::clone(&rev_z), extra_bar: Rc::clone(&extra_z) },
        after_ca_view,
        (180.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_z.core_mut().paint.set_native_dot_cycles(true);
    rt_z.core_mut().set_paint_keep_force_copy(true);
    rt_z.frame(0.0);
    let before_after_inst = match &rt_z.core().paint.keep.dot_cycles[0].kind {
        crate::runtime::paint_keep::cycle::dot_cycle::KeptDotKind::Ca(c) => c.after_instance,
        _ => panic!("expected CA dot_cycle candidate"),
    };
    extra_z.set(true);
    rev_z.set(1);
    assert!(rt_z.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt_z.core().last_repaint_spliced());
    let after_after_inst = match &rt_z.core().paint.keep.dot_cycles[0].kind {
        crate::runtime::paint_keep::cycle::dot_cycle::KeptDotKind::Ca(c) => c.after_instance,
        _ => panic!("expected CA dot_cycle candidate"),
    };
    assert_eq!(
        after_after_inst, before_after_inst,
        "zero-length shape growing after CA DotCycle must not shift preceding after_instance"
    );
    rt_z.frame(DT);
}

#[test]
fn paint_cycle_tick_tree_order_open_layer_advances_paint_id_for_arm_cycle() {
    struct TickState {
        rev: Rc<Cell<u64>>,
    }
    fn view(s: &TickState, _: &mut Cx<TickState>) -> El {
        let rev = Rc::clone(&s.rev);
        col()
            .key("root")
            .size(160.0, 80.0)
            .fill(BG)
            .child(
                el().key("badge")
                    .paint_order(1)
                    .absolute(120.0, 4.0)
                    .size(24.0, 12.0)
                    .fill(SIBLING),
            )
            .child(
                el().key("dot")
                    .absolute(8.0, 20.0)
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: CYCLE_STOPS,
                        still: 0.6,
                        fps: 15.0,
                    }),
            )
            .child(
                col()
                    .key("panel")
                    .absolute(0.0, 16.0)
                    .size(112.0, 32.0)
                    .fill(SIBLING)
                    .opacity(0.65)
                    .child(el().key("chart").size(112.0, 24.0).shape_with_rev(
                        Rc::clone(&s.rev),
                        move |[_w, h], _, sh| {
                            if rev.get() == 0 {
                                sh.rect([52.0, 2.0, 16.0, h - 4.0], BAR_A)
                                    .rect([76.0, 2.0, 16.0, h - 4.0], BAR_B)
                            } else {
                                // Expands into the cycling dot's rect at (8, 20, 16, 16).
                                sh.rect([4.0, 2.0, 56.0, h - 4.0], BAR_A)
                                    .rect([76.0, 2.0, 20.0, h - 4.0], BAR_B)
                            }
                        },
                    )),
            )
            .child(
                el().key("toast")
                    .absolute(120.0, 60.0)
                    .size(24.0, 12.0)
                    .fill(BAR_B)
                    .raise(),
            )
    }

    let make = || {
        let rev = Rc::new(Cell::new(0u64));
        let mut rt = Runtime::new(
            TickState {
                rev: Rc::clone(&rev),
            },
            view,
            (160.0, 80.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.wall_start = Some(crate::time::now());
        rt.frame(0.0);
        (rt, rev)
    };
    let arm_tick = |rt: &mut Runtime<TickState>| {
        let due = rt.wake_deadline().expect("stepped cycle wake");
        rt.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(due + 0.01));
    };

    let (mut web, rev) = make();
    let (mut ordinary, ord_rev) = make();
    assert!(web.core().paint.fast.last_build_tree_order);
    assert!(web.core().tree.has_raise);
    assert!(
        web.core()
            .instances
            .iter()
            .any(|q| q.params[1] == KIND_LAYER)
    );
    let paint0 = web.core().cycle_paint().0;

    // Tick 0 (no shape bump): keeps paint id stable for cached `arm_cycle` runs.
    arm_tick(&mut web);
    assert!(web.core_mut().paint_cycle_tick());
    assert!(!web.core().cycle_shape_spliced());
    assert_eq!(web.core().cycle_paint().0, paint0);

    // Tick 1 (shape expands over dot inside open layer): splices in place AND bumps paint id so
    // the next pure dot tick misses any stale pre-splice `(paint0, size)` `arm_cycle` cull cache.
    rev.set(1);
    ord_rev.set(1);
    arm_tick(&mut web);
    assert!(web.core_mut().paint_cycle_tick());
    assert!(web.core().cycle_shape_spliced());
    assert_eq!(web.core().cycle_paint().0, paint0 + 1);
    ordinary.core_mut().set_loop_check_clock(web.core().clock);
    ordinary.frame(DT);
    assert_instances_bit_identical(
        &web,
        &ordinary,
        "paint_cycle_tick open-layer tree_order splice",
    );

    // Tick 2 (pure dot tick): clears `cycle_shape_spliced`, preserves `paint0 + 1` for `arm_cycle`.
    arm_tick(&mut web);
    assert!(web.core_mut().paint_cycle_tick());
    assert!(!web.core().cycle_shape_spliced());
    assert_eq!(web.core().cycle_paint().0, paint0 + 1);
}

#[test]
fn quiet_promotion_splices_and_preserves_keep_across_real_hover_interaction() {
    struct PromoState {
        rev: Rc<Cell<u64>>,
        show_spacer: bool,
        extra_child: bool,
    }

    fn view(s: &PromoState, _: &mut Cx<PromoState>) -> El {
        let r = Rc::clone(&s.rev);
        let btn = el()
            .key("hover-btn")
            .size(80.0, 24.0)
            .fill(SIBLING)
            .hover(Color::WHITE)
            .hover_motion_within(rune_motion::Anim::INSTANT, rune_motion::Anim::INSTANT);
        let mut shape_el = el()
            .key("chart")
            .size(64.0, 24.0)
            .shape_with_rev(Rc::clone(&s.rev), move |_, _, sh| {
                let c = if r.get() == 0 { BAR_A } else { BAR_B };
                sh.rect([0.0, 0.0, 64.0, 24.0], c)
            });
        if s.extra_child {
            shape_el = shape_el.child(el().key("inner-dot").size(4.0, 4.0).fill(SIBLING));
        }
        let mut root = col().key("root").size(220.0, 240.0).fill(BG);
        if s.show_spacer {
            root = root.child(el().key("spacer").size(80.0, 30.0));
        }
        root = root.child(btn);
        for i in 0..24 {
            root = root.child(el().key(format!("sib-{i}")).size(20.0, 4.0).fill(SIBLING));
        }
        root.child(shape_el)
    }

    let make = |extra_child: bool| {
        let rev = Rc::new(Cell::new(0u64));
        let mut rt = Runtime::new(
            PromoState { rev: Rc::clone(&rev), show_spacer: true, extra_child },
            view,
            (220.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        rt.pointer_move(40.0, 12.0);
        rt.frame(DT);
        (rt, rev)
    };

    // 1. Leaf splice succeeds when removing the spacer slides `hover-btn` under the parked pointer
    //    during `Hold`, naturally triggering `update_interaction` (`last_build_interaction == true`).
    let (mut rt, rev) = make(false);
    let (mut live_ref, ref_rev) = make(false);
    rev.set(1);
    ref_rev.set(1);
    rt.update(|s, tx| { tx.instant(); s.show_spacer = false; });
    live_ref.update(|s, tx| { tx.instant(); s.show_spacer = false; });
    RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(DT);
    });
    assert!(rt.core().paint.fast.last_build_interaction, "Hold pass must trigger real hover interaction");
    let build_before = rt.core().tree.build_gen;
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().last_repaint_spliced(), "isolated leaf splice must succeed under real hover interaction");
    assert_eq!(rt.core().tree.build_gen, build_before);
    live_ref.frame(DT);
    assert_instances_bit_identical(&rt, &live_ref, "quiet leaf splice under real hover interaction");
    // Subsequent frame must paint the retargeted hover state identically to the Live reference.
    rt.frame(DT);
    live_ref.frame(DT);
    assert_instances_bit_identical(&rt, &live_ref, "next frame after quiet leaf splice preserves hover");

    // 2. Non-leaf fallback `self.build()` with real instant hover mutation flushes `scene.present()`
    //    into `PaintKeep::moved`, keeping `hits >= 24` while matching a full `off_once` repaint 0-LSB.
    let (mut rt2, rev2) = make(true);
    let (mut full_ref, full_rev) = make(true);
    rev2.set(1);
    full_rev.set(1);
    rt2.update(|s, tx| { tx.instant(); s.show_spacer = false; });
    full_ref.update(|s, tx| { tx.instant(); s.show_spacer = false; });
    for r in [&mut rt2, &mut full_ref] {
        RuntimeCore::with_passive_shape_mode_in(r, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
            r.frame(DT);
        });
        assert!(r.core().paint.fast.last_build_interaction);
    }
    full_ref.core_mut().paint.keep.off_once = true;
    assert!(rt2.core_mut().repaint_dirty_versioned_shapes());
    assert!(full_ref.core_mut().repaint_dirty_versioned_shapes());
    assert!(!rt2.core().last_repaint_spliced());
    let (hits, _) = rt2.core().paint.keep_frame_counts();
    assert!(hits >= 24, "fallback Hold -> Live build must preserve PaintKeep hits (got hits={hits})");
    assert_instances_bit_identical(&rt2, &full_ref, "fallback Hold -> Live with real hover matches full repaint");
}