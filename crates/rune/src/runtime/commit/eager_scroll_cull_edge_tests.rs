//! Edge-case parity tests for [`super::eager_scroll_cull`]: fractional `gap` bottom extent,
//! transformed list wrapper fail-closed, horizontal `.mx(0.1)` 0-ULP parity, keyed-path
//! `Cx::layout` pinning, and single-row `scroll_into_view("row-0/title")` materialization.

use crate::render::Instance;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, row, text};

const ROW_H: f32 = 34.0;
const DT: f64 = 1.0 / 120.0;
const BG: Color = Color {
    r: 0.02,
    g: 0.02,
    b: 0.03,
    a: 1.0,
};
const ROW_A: Color = Color {
    r: 0.06,
    g: 0.07,
    b: 0.09,
    a: 1.0,
};
const ROW_B: Color = Color {
    r: 0.08,
    g: 0.09,
    b: 0.12,
    a: 1.0,
};

fn instance_bits(i: &Instance) -> [[u32; 4]; 8] {
    [
        i.rect.map(f32::to_bits),
        i.radii.map(f32::to_bits),
        i.fill.map(f32::to_bits),
        i.border.map(f32::to_bits),
        i.params.map(f32::to_bits),
        i.uv.map(f32::to_bits),
        i.clip.map(f32::to_bits),
        i.fade,
    ]
}

fn assert_instances_bit_identical(culled: &[Instance], reference: &[Instance], label: &str) {
    assert_eq!(
        culled.len(),
        reference.len(),
        "{label}: instance count mismatch"
    );
    for (idx, (a, b)) in culled.iter().zip(reference.iter()).enumerate() {
        assert_eq!(
            instance_bits(a),
            instance_bits(b),
            "{label}: instance {idx} diverged"
        );
    }
}

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a crate::runtime::types::Node {
    rt.core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

#[test]
fn fractional_gap_stick_bottom_keeps_zero_ulp_extent_and_visible_bottom_rows() {
    const N: usize = 2_000;
    fn gap_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let rows = (0..N).map(|i| {
            row()
                .key(format!("row-{i}"))
                .w_full()
                .h(ROW_H)
                .fill(if i % 2 == 0 { ROW_A } else { ROW_B })
                .child(
                    text(format!("Gap row {i:04}"))
                        .key(format!("title-{i}"))
                        .font(style)
                        .color(Color::WHITE),
                )
        });
        col().w_full().h_full().fill(BG).child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::stick_bottom())
                .child(col().key("rows").w_full().gap(0.1).children(rows)),
        )
    }

    let mut culled = Runtime::new((), gap_view, (960.0, 600.0), Env::new(true, 2.0));
    let mut reference = Runtime::new((), gap_view, (960.0, 600.0), Env::new(true, 2.0));
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;
    culled.frame(0.0);
    reference.frame(0.0);

    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert_eq!(
        culled.scroll_max_f64("vp").unwrap().1.to_bits(),
        reference.scroll_max_f64("vp").unwrap().1.to_bits(),
        "stick_bottom with gap(0.1) must have 0-ULP scroll_max parity"
    );
    assert_eq!(
        culled.scroll_offset_f64("vp").unwrap().1.to_bits(),
        reference.scroll_offset_f64("vp").unwrap().1.to_bits(),
        "stick_bottom with gap(0.1) must have 0-ULP scroll_y parity"
    );
    assert_instances_bit_identical(
        culled.instances(),
        reference.instances(),
        "gap(0.1) stick_bottom",
    );
    // Last visible rows at the bottom must all be materialized while far-top rows stay deferred.
    for i in (N - 18)..N {
        let t = node_by_key(&culled, &format!("title-{i}"));
        assert!(
            !t.deferred_offscreen(),
            "bottom row {i} must not be deferred"
        );
        assert!(
            t.text_layout().is_some(),
            "bottom row {i} must have shaped text_layout"
        );
    }
    assert!(node_by_key(&culled, "title-50").text_layout().is_none());
}

#[test]
fn transformed_list_wrapper_fails_closed_cleanly() {
    fn wrapped_offset_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let rows = (0..200usize).map(|i| {
            row()
                .key(format!("row-{i}"))
                .w_full()
                .h(ROW_H)
                .fill(if i % 2 == 0 { ROW_A } else { ROW_B })
                .child(
                    text(format!("Row {i}"))
                        .key(format!("title-{i}"))
                        .font(style)
                        .color(Color::WHITE),
                )
        });
        col().w_full().h_full().fill(BG).child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .offset(0.0, -3400.0)
                        .children(rows),
                ),
        )
    }

    let mut culled = Runtime::new((), wrapped_offset_view, (960.0, 600.0), Env::new(true, 2.0));
    let mut reference = Runtime::new((), wrapped_offset_view, (960.0, 600.0), Env::new(true, 2.0));
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;
    culled.frame(0.0);
    reference.frame(0.0);

    assert!(
        culled.core().commit.eager_scroll_cull.is_empty(),
        "offset-transformed list wrapper must fail closed"
    );
    assert_instances_bit_identical(
        culled.instances(),
        reference.instances(),
        "transformed wrapper",
    );
    assert!(node_by_key(&culled, "title-110").text_layout().is_some());
}

#[test]
fn fractional_horizontal_margin_mx_matches_taffy_zero_ulp() {
    fn mx_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let rows = (0..200usize).map(|i| {
            row()
                .key(format!("row-{i}"))
                .h(ROW_H)
                .mx(0.1)
                .fill(if i % 2 == 0 { ROW_A } else { ROW_B })
                .child(
                    text(format!("MX {i}"))
                        .key(format!("title-{i}"))
                        .font(style)
                        .color(Color::WHITE),
                )
        });
        col().w_full().h_full().fill(BG).child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(col().w_full().children(rows)),
        )
    }

    let mut culled = Runtime::new((), mx_view, (960.0, 600.0), Env::new(true, 2.0));
    let mut reference = Runtime::new((), mx_view, (960.0, 600.0), Env::new(true, 2.0));
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;
    culled.frame(0.0);
    reference.frame(0.0);

    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert_instances_bit_identical(culled.instances(), reference.instances(), "mx(0.1) 0-ULP");
    for i in 0..200 {
        let k = format!("row-{i}");
        assert_eq!(
            culled.node_target(culled.tree.find_slot(|n| n.key.as_deref() == Some(k.as_str())).unwrap()).map(f32::to_bits),
            reference.node_target(reference.tree.find_slot(|n| n.key.as_deref() == Some(k.as_str())).unwrap()).map(f32::to_bits),
            "row {i} horizontal target with mx(0.1) must be 0-ULP bit-identical"
        );
    }
}

#[test]
fn scoped_key_path_scroll_into_view_materializes_only_target_row() {
    fn shared_child_key_view(_: &(), cx: &mut Cx<()>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        // Also exercise a keyed-path `Cx::layout("row-180/title")` read on an offscreen row!
        let _ = cx.layout("row-180/title");
        let rows = (0..300usize).map(|i| {
            row()
                .key(format!("row-{i}"))
                .w_full()
                .h(ROW_H)
                .px(12.0)
                .center_y()
                .fill(if i % 2 == 0 { ROW_A } else { ROW_B })
                .child(
                    text(format!("Shared title {i:04}"))
                        .key("title")
                        .font(style)
                        .color(Color::WHITE),
                )
        });
        col().w_full().h_full().fill(BG).child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(col().key("rows").w_full().children(rows)),
        )
    }

    let mut culled = Runtime::new(
        (),
        shared_child_key_view,
        (960.0, 600.0),
        Env::new(true, 2.0),
    );
    let mut reference = Runtime::new(
        (),
        shared_child_key_view,
        (960.0, 600.0),
        Env::new(true, 2.0),
    );
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;
    culled.frame(0.0);
    reference.frame(0.0);

    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    // Row 180 was read via `cx.layout("row-180/title")`, so its child must stay pinned & non-zero.
    let read_title = culled
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.named("row-180/title"))
        .expect("row-180/title");
    assert!(
        !read_title.deferred_offscreen(),
        "cx.layout(\"row-180/title\") must pin row-180"
    );
    let (rw, rh) = culled.node_size(read_title); assert!(rw > 0.0 && rh > 0.0);

    // Reveal `"row-0/title"` while row 250 is far offscreen: only row-0 matches, NOT row-250!
    culled.update(|_, tx| {
        tx.instant();
        tx.scroll_into_view("row-0/title");
    });
    reference.update(|_, tx| {
        tx.instant();
        tx.scroll_into_view("row-0/title");
    });
    culled.frame(DT);
    reference.frame(DT);

    assert_instances_bit_identical(
        culled.instances(),
        reference.instances(),
        "scroll_into_view row-0/title",
    );
    let far_title = culled
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.named("row-250/title"))
        .expect("row-250/title");
    assert!(
        far_title.deferred_offscreen() && far_title.text_layout().is_none(),
        "revealing row-0/title must not materialize unrelated row-250/title"
    );
}

#[test]
fn incremental_cull_cache_reuses_row_spans_across_mutation_focus_swap_and_scroll() {
    #[derive(Clone)]
    struct IncState {
        order: Vec<usize>,
        rev: Vec<u32>,
        focusable_row: usize,
        header_tick: u32,
    }

    fn inc_view(s: &IncState, _: &mut Cx<IncState>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let rows = s.order.iter().map(|&id| {
            let rev = s.rev[id];
            let is_focusable = id == s.focusable_row;
            crate::memo(format!("memo-row-{id}"), (rev, is_focusable), move || {
                let mut r = row()
                    .w_full()
                    .h(ROW_H)
                    .px(12.0)
                    .center_y()
                    .fill(if id % 2 == 0 { ROW_A } else { ROW_B })
                    .child(
                        text(format!("Item {id:04} r{rev}"))
                            .key(format!("title-{id}"))
                            .font(style)
                            .color(Color::WHITE),
                    );
                if is_focusable {
                    r = r.focusable(true);
                }
                r
            })
        });
        col()
            .w_full()
            .h_full()
            .fill(BG)
            .child(
                text(format!("hdr-{}", s.header_tick))
                    .key("hdr")
                    .font(style)
                    .color(Color::WHITE),
            )
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(col().key("rows").w_full().children(rows)),
            )
    }

    let n = 500usize;
    let init = IncState {
        order: (0..n).collect(),
        rev: vec![0; n],
        focusable_row: 300,
        header_tick: 0,
    };
    let mut culled = Runtime::new(init.clone(), inc_view, (960.0, 600.0), Env::new(true, 2.0));
    let mut reference = Runtime::new(init, inc_view, (960.0, 600.0), Env::new(true, 2.0));
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;
    culled.frame(0.0);
    reference.frame(0.0);

    // Warm commit 2 so `row_ids_hash` holds committed non-zero NodeIds.
    culled.update(|s, _| s.header_tick = 1);
    reference.update(|s, _| s.header_tick = 1);
    culled.frame(DT);
    reference.frame(DT);

    let ptr_warm = culled.core().commit.eager_scroll_cull.viewports()[0].rows_ptr();
    assert!(
        culled.core().commit.eager_scroll_cull.viewports()[0]
            .pinned_children
            .contains(&300),
        "focusable offscreen row 300 must be statically pinned"
    );
    assert!(node_by_key(&culled, "title-200").text_layout().is_none());

    // 1. Mutate one visible row and one offscreen row: must reuse `Rc<[RowSpan]>` with zero
    //    reallocation and keep bit-exact parity with unculled reference.
    culled.update(|s, _| {
        s.rev[3] += 1;
        s.rev[220] += 1;
    });
    reference.update(|s, _| {
        s.rev[3] += 1;
        s.rev[220] += 1;
    });
    culled.frame(DT);
    reference.frame(DT);
    assert_eq!(
        culled.core().commit.eager_scroll_cull.viewports()[0].rows_ptr(),
        ptr_warm,
        "partial row mutation must reuse cached Rc<[RowSpan]>"
    );
    assert!(node_by_key(&culled, "title-220").text_layout().is_none());
    assert_instances_bit_identical(
        culled.instances(),
        reference.instances(),
        "partial row mutation",
    );

    // 2. Move focus to offscreen row 300 (keyed by `memo("memo-row-300", ..)`): focus lands
    //    identically to the unculled reference while reusing `Rc<[RowSpan]>`.
    culled.update(|_, tx| tx.focus("memo-row-300", true));
    reference.update(|_, tx| tx.focus("memo-row-300", true));
    culled.frame(DT);
    reference.frame(DT);
    assert_eq!(
        culled.core().commit.eager_scroll_cull.viewports()[0].rows_ptr(),
        ptr_warm,
        "focus change must reuse cached Rc<[RowSpan]>"
    );
    let c_focus = culled.core().kbd.focus.path();
    let r_focus = reference.core().kbd.focus.path();
    assert!(
        c_focus.is_some_and(|p| p.ends_with("memo-row-300")),
        "Tx::focus must land on offscreen focusable memo-row-300, got {c_focus:?}"
    );
    assert_eq!(c_focus, r_focus);

    // 3. Move static pin from row 300 to row 310 via memoized row rebuild.
    culled.update(|s, _| s.focusable_row = 310);
    reference.update(|s, _| s.focusable_row = 310);
    culled.frame(DT);
    reference.frame(DT);
    let pinned = &culled.core().commit.eager_scroll_cull.viewports()[0].pinned_children;
    assert!(
        !pinned.contains(&300),
        "row 300 must be unpinned after losing focusable"
    );
    assert!(
        pinned.contains(&310),
        "row 310 must be pinned after gaining focusable"
    );
    assert_eq!(
        culled.core().commit.eager_scroll_cull.viewports()[0].rows_ptr(),
        ptr_warm
    );

    // 4. Swap two memoized rows (unpinned row 250 and statically pinned row 310) with zero
    //    per-row rebuilds: `row_ids_hash` must detect the swap and update `pinned_children`!
    culled.update(|s, _| s.order.swap(250, 310));
    reference.update(|s, _| s.order.swap(250, 310));
    culled.frame(DT);
    reference.frame(DT);
    let pinned_after_swap = &culled.core().commit.eager_scroll_cull.viewports()[0].pinned_children;
    assert!(
        pinned_after_swap.contains(&250) && !pinned_after_swap.contains(&310),
        "swapped memoized rows must refresh static pins via row_ids_hash: {pinned_after_swap:?}"
    );
    // Swapping two keyed memo rows swaps their `RowSpan::row_slot` entries, so `Rc<[RowSpan]>`
    // is rebuilt rather than reusing `ptr_warm`.

    // 5. Scroll offscreen rows into view and back offscreen, verifying bit-exact parity.
    for y in [7_200.0, 0.0, 12_000.0] {
        culled.update(|_, tx| {
            tx.instant();
            tx.scroll_to_y("vp", y);
        });
        reference.update(|_, tx| {
            tx.instant();
            tx.scroll_to_y("vp", y);
        });
        culled.frame(DT);
        reference.frame(DT);
        assert_instances_bit_identical(
            culled.instances(),
            reference.instances(),
            &format!("incremental cull scroll y={y}"),
        );
    }
}

#[test]
fn eager_auto_height_nowrap_grid_rows_activate_scroll_cull_and_match_unculled_parity() {
    #[derive(Clone)]
    struct State {
        active: usize,
    }
    const ROWS: usize = 90;
    const COLS: usize = 8;

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        col().w_full().h_full().fill(BG).child(
            col()
                .key("grid-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("grid-eager")
                        .gap(2.0)
                        .children((0..ROWS).map(|r| {
                            let base = r * COLS;
                            // Auto-height NoWrap Row whose height is derived from fixed 28pt cells.
                            row()
                                .key(format!("gr-{r}"))
                                .gap(2.0)
                                .children((0..COLS).map(|c| {
                                    let idx = base + c;
                                    row()
                                        .key(format!("g-{idx}"))
                                        .size(64.0, 28.0)
                                        .px(4.0)
                                        .center_y()
                                        .fill(if idx == s.active { ROW_B } else { ROW_A })
                                        .child(
                                            text(format!("R{r}C{c}"))
                                                .font(font)
                                                .color(Color::WHITE)
                                                .truncate(),
                                        )
                                }))
                        })),
                ),
        )
    }

    let env = Env::new(true, 1.0);
    let mut culled = Runtime::new(State { active: 0 }, view, (600.0, 240.0), env);
    culled.set_paint_keep_strict(true);
    let mut reference = Runtime::new(State { active: 0 }, view, (600.0, 240.0), env);
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;

    culled.frame(0.0);
    reference.frame(0.0);
    assert!(
        !culled
            .core()
            .commit
            .eager_scroll_cull
            .viewports()
            .is_empty(),
        "Auto-height NoWrap grid rows must arm ScrollCullTarget"
    );
    assert!(
        culled.tree.find_slot(|n| n.deferred_offscreen()).is_some(),
        "offscreen derived-height grid rows must defer interior layout"
    );
    assert_eq!(
        culled.scroll_max_f64("grid-scroll").unwrap().1.to_bits(),
        reference.scroll_max_f64("grid-scroll").unwrap().1.to_bits(),
        "derived-grid-f0 scroll_max"
    );
    assert_instances_bit_identical(culled.instances(), reference.instances(), "derived-grid-f0");

    // Scroll down so previously visible rows transition to deferred (`materialize.rs:371-378`),
    // then trigger a partial-dirty commit (exercising N-child reuse + deferred placement zeroing).
    for (step, (scroll_y, active)) in [
        (900.0, 0usize),
        (900.0, 32 * COLS + 3),
        (1800.0, 62 * COLS + 5),
        (0.0, 2 * COLS + 1),
    ]
    .into_iter()
    .enumerate()
    {
        culled.update(|s, tx| {
            tx.instant();
            s.active = active;
            tx.scroll_to_y("grid-scroll", scroll_y);
        });
        reference.update(|s, tx| {
            tx.instant();
            s.active = active;
            tx.scroll_to_y("grid-scroll", scroll_y);
        });
        culled.frame(DT * (step + 1) as f64);
        reference.frame(DT * (step + 1) as f64);
        assert_eq!(culled.paint_keep_mismatches(), 0, "step {step} paint keep");
        assert_instances_bit_identical(
            culled.instances(),
            reference.instances(),
            &format!("derived-grid-step-{step}-y{scroll_y}"),
        );
    }
}
#[test]
fn stale_focused_descendant_in_offscreen_row_unpins_when_removed_or_disabled() {
    const N: usize = 400;

    struct State {
        has_child_btn: bool,
        disable_child_btn: bool,
        disable_row_ancestor: bool,
        read_layout: bool,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        cx.web_focus();
        if s.read_layout {
            let _ = cx.layout("title-10");
        }
        let rows = (0..N).map(|i| {
            let mut r = row()
                .key(format!("row-{i}"))
                .w_full()
                .h(ROW_H)
                .fill(if i % 2 == 0 { ROW_A } else { ROW_B })
                .child(
                    text(format!("Item {i:03}"))
                        .key(format!("title-{i}"))
                        .font(style)
                        .color(Color::WHITE),
                );
            if i == 280 && s.has_child_btn {
                r = r.disabled(s.disable_row_ancestor).child(
                    row()
                        .key("row-btn")
                        .size(48.0, 24.0)
                        .focusable(true)
                        .on_press(|_: &mut State| {})
                        .disabled(s.disable_child_btn),
                );
            }
            r
        });
        col().w_full().h_full().fill(BG).child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(col().key("rows").w_full().children(rows)),
        )
    }

    for read_layout in [false, true] {
        let mut rt = Runtime::new(
            State {
                has_child_btn: true,
                disable_child_btn: false,
                disable_row_ancestor: false,
                read_layout,
            },
            view,
            (960.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("row-btn", true));
        rt.frame(DT);
        assert!(
            rt.core().commit.eager_scroll_cull.viewports()[0]
                .pinned_children
                .contains(&280),
            "read_layout={read_layout}: focused offscreen child must pin row 280"
        );

        // Disabling the focused child must unpin row 280 on the very same commit.
        rt.update(|s, _| s.disable_child_btn = true);
        rt.frame(2.0 * DT);
        assert!(
            !rt.core().commit.eager_scroll_cull.viewports()[0]
                .pinned_children
                .contains(&280),
            "read_layout={read_layout}: disabling focused descendant must unpin row 280"
        );

        // Re-enable and re-focus, then disable the row ancestor: descendant must not keep row pinned.
        rt.update(|s, tx| {
            s.disable_child_btn = false;
            tx.focus("row-btn", true);
        });
        rt.frame(3.0 * DT);
        assert!(rt.core().commit.eager_scroll_cull.viewports()[0].pinned_children.contains(&280));
        rt.update(|s, _| s.disable_row_ancestor = true);
        rt.frame(4.0 * DT);
        assert!(
            !rt.core().commit.eager_scroll_cull.viewports()[0]
                .pinned_children
                .contains(&280),
            "read_layout={read_layout}: disabling row ancestor must unpin row 280"
        );

        // Re-enable and re-focus, then remove the child entirely: row 280 must unpin cleanly.
        rt.update(|s, tx| {
            s.disable_row_ancestor = false;
            tx.focus("row-btn", true);
        });
        rt.frame(5.0 * DT);
        assert!(
            rt.core().commit.eager_scroll_cull.viewports()[0]
                .pinned_children
                .contains(&280),
        );
        rt.update(|s, _| s.has_child_btn = false);
        rt.frame(6.0 * DT);
        assert!(
            !rt.core().commit.eager_scroll_cull.viewports()[0]
                .pinned_children
                .contains(&280),
            "read_layout={read_layout}: removing focused descendant must unpin row 280"
        );
    }
}

#[test]
fn deferred_offscreen_width_only_sparse_dirty_entering_and_clean_parity() {
    use rune_motion::{Curve, Mount, NodeSpec, Phase, Transition, prop};

    use crate::runtime::MRect;

    const ROWS: usize = 96;
    struct State {
        tall_64: bool,
        rename_65: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("root").w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec::default())
                .child(col().key("list").w_full().children((0..ROWS).map(|i| {
                    let key = if i == 65 && s.rename_65 {
                        "r65-renamed".to_owned()
                    } else {
                        format!("r{i}")
                    };
                    let h = if i == 64 && s.tall_64 { 40.0 } else { 32.0 };
                    row()
                        .key(key)
                        .w_full()
                        .h(h)
                        .child(text(format!("row-{i:03}")))
                        .child(text("steady-col"))
                }))),
        )
    }

    let mut rt = Runtime::new(
        State { tall_64: false, rename_65: false },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let idx_of = |rt: &Runtime<State>, key: &str| {
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some(key))
            .unwrap()
    };
    let (r59, r60, r61, r62, r63, r64, r65, r66) = (
        idx_of(&rt, "r59"),
        idx_of(&rt, "r60"),
        idx_of(&rt, "r61"),
        idx_of(&rt, "r62"),
        idx_of(&rt, "r63"),
        idx_of(&rt, "r64"),
        idx_of(&rt, "r65"),
        idx_of(&rt, "r66"),
    );
    let r60_id = rt.core().tree.node(r60).id;
    let r61_id = rt.core().tree.node(r61).id;
    let r62_id = rt.core().tree.node(r62).id;
    let r65_id = rt.core().tree.node(r65).id;
    let r62_child = rt.core().tree.first_present_child(r62).unwrap();
    let r62_child_id = rt.core().tree.node(r62_child).id;
    let r61_rect = rt.node_local(r61);
    let r62_rect = rt.node_local(r62);

    // Dirty rows (opacity-only and frame-animating) plus an entering row staying in place.
    rt.core_mut()
        .scene
        .animate(r60_id, prop::OPACITY, 0.5, Curve::linear(0.5));
    rt.core_mut().scene.animate(
        r61_id,
        prop::FRAME,
        MRect::new(r61_rect.x, r61_rect.y + 40.0, r61_rect.w, r61_rect.h),
        Curve::linear(0.5),
    );
    rt.core_mut().scene.insert(
        r62_id,
        NodeSpec::new(r62_rect).transition(Transition::opacity()),
        Mount::Initial,
    );
    rt.core_mut().scene.reenter(r62_id);
    assert_eq!(rt.core().scene.phase(r62_id), Some(Phase::Entering));
    assert_eq!(rt.core().scene_phase(r62_child_id), Some(Phase::Present));

    {
        let core = rt.core();
        let culls = core.commit.eager_scroll_cull.viewports();
        assert!(
            culls[0]
                .unpinned_offscreen_run_at_tree(&core.tree, r59)
                .is_some_and(|(s, e)| s <= r59 && e >= r66)
        );
        assert!(
            culls[0]
                .unpinned_offscreen_row_ordinals_at(&core.tree, r59)
                .is_some_and(|(s, e)| s == 59 && e == ROWS)
        );
        let sparse_limit = core.tree.live_len() / 8;
        assert!(core.scene.store().active_len() > 0 && core.scene.store().active_len() < sparse_limit);
    }

    // 1. Width-only resize leaves untouched deferred offscreen rows out of CommitDelta and deferred.
    rt.set_viewport((820.0, 240.0), 1.0);
    let mut tx = rt.transaction();
    tx.relayout = true;
    let measured = rt.measure(&tx);
    assert!(measured.delta.inserted.is_empty());
    assert!(measured.delta.removed.is_empty());
    for row_slot in [r59, r63] {
        let tree = &rt.core().tree;
        let child = tree.first_present_child(row_slot).unwrap();
        assert!(tree.node(child).deferred_offscreen() && tree.node(child).text_layout().is_none());
        assert!((measured.geom(tree).local_tree(tree, row_slot).w - 820.0).abs() < 0.01);
    }
    rt.core_mut().discard_measured(measured);
    rt.frame(DT);
    assert!((rt.node_local(idx_of(&rt, "r59")).w - 820.0).abs() < 0.01);
    let r60_op = rt
        .core()
        .scene
        .store()
        .target(r60_id, prop::OPACITY)
        .or_else(|| rt.core().scene_get(r60_id, prop::OPACITY));
    assert_eq!(r60_op, Some(1.0), "dirty offscreen opacity row must be reconciled");
    let r61_frame = rt
        .core()
        .scene
        .store()
        .target(r61_id, prop::FRAME)
        .or_else(|| rt.core().scene_get(r61_id, prop::FRAME))
        .unwrap();
    assert!(
        (r61_frame.w - 820.0).abs() < 0.01 && (r61_frame.y - r61_rect.y).abs() < 0.01,
        "dirty offscreen frame row must be reconciled: {r61_frame:?}"
    );
    assert!(rt.core().scene_contains(r62_id));

    // 2. Height change on r64 and key rename on r65 enter CommitDelta while r59/r63 stay clean.
    rt.update(|s, tx| {
        tx.instant();
        s.tall_64 = true;
        s.rename_65 = true;
    });
    let mut tx = rt.transaction();
    tx.instant();
    let measured = rt.measure(&tx);
    let r65_new = idx_of(&rt, "r65-renamed");
    assert_ne!(rt.core().tree.node(r65_new).id, r65_id);
    assert!(measured.delta.updated.contains(&r64) || measured.delta.inserted.contains(&r64));
    assert!(
        measured.delta.inserted.contains(&r65_new) || measured.delta.updated.contains(&r65_new)
    );
    for clean_slot in [r59, r63] {
        assert!(!measured.delta.updated.contains(&clean_slot));
        assert!(!measured.delta.inserted.contains(&clean_slot));
        let tree = &rt.core().tree;
        let child = tree.first_present_child(clean_slot).unwrap();
        assert!(tree.node(child).deferred_offscreen());
    }
    rt.core_mut().discard_measured(measured);
    rt.frame(DT);
    assert!((rt.node_local(idx_of(&rt, "r64")).h - 40.0).abs() < 0.01);
    assert!(rt.core().tree.find_slot(|n| n.key.as_deref() == Some("r65")).is_none());
    assert!(rt.core().tree.find_slot(|n| n.key.as_deref() == Some("r65-renamed")).is_some());
}
