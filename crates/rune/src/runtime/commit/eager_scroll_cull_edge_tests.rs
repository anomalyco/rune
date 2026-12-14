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
        .nodes
        .iter()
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
            node_by_key(&culled, &k).target.map(f32::to_bits),
            node_by_key(&reference, &k).target.map(f32::to_bits),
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
        .nodes
        .iter()
        .find(|n| n.named("row-180/title"))
        .expect("row-180/title");
    assert!(
        !read_title.deferred_offscreen(),
        "cx.layout(\"row-180/title\") must pin row-180"
    );
    assert!(read_title.local.w > 0.0 && read_title.local.h > 0.0);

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
        .nodes
        .iter()
        .find(|n| n.named("row-250/title"))
        .expect("row-250/title");
    assert!(
        far_title.deferred_offscreen() && far_title.text_layout().is_none(),
        "revealing row-0/title must not materialize unrelated row-250/title"
    );
}
