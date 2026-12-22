//! Parity, memory-bound, and fail-closed safety tests for [`super::eager_scroll_cull`].

use crate::render::Instance;
use crate::{
    Color, Cx, El, Env, Runtime, ScrollSpec, TextEdit, TextStyle, col, row, text, text_input,
};

pub(super) const ROW_H: f32 = 34.0;
const ROW_COUNT: usize = 2_000;
pub(super) const DT: f64 = 1.0 / 120.0;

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

pub(super) fn assert_instances_bit_identical(culled: &[Instance], reference: &[Instance], label: &str) {
    assert_eq!(
        culled.len(),
        reference.len(),
        "{label}: visible instance count mismatch ({} vs {})",
        culled.len(),
        reference.len()
    );
    for (idx, (a, b)) in culled.iter().zip(reference.iter()).enumerate() {
        assert_eq!(
            instance_bits(a),
            instance_bits(b),
            "{label}: instance {idx} diverged"
        );
    }
}

fn scrollbar_thumb(rt_scroll_offset: f64, rt_scroll_max: f64, vp_h: f64) -> (f64, f64) {
    let content_h = rt_scroll_max + vp_h;
    let thumb_frac = if content_h > 0.0 {
        vp_h / content_h
    } else {
        1.0
    };
    let pos_frac = if rt_scroll_max > 0.0 {
        rt_scroll_offset / rt_scroll_max
    } else {
        0.0
    };
    (thumb_frac, pos_frac)
}

fn assert_scroll_and_hits_parity<S: 'static>(
    culled: &Runtime<S>,
    reference: &Runtime<S>,
    vp_key: &str,
    vp_w: f32,
    vp_h: f32,
    label: &str,
) {
    assert_instances_bit_identical(culled.instances(), reference.instances(), label);

    let c_off = culled
        .scroll_offset_f64(vp_key)
        .expect("culled scroll offset");
    let r_off = reference
        .scroll_offset_f64(vp_key)
        .expect("ref scroll offset");
    let c_max = culled.scroll_max_f64(vp_key).expect("culled scroll max");
    let r_max = reference.scroll_max_f64(vp_key).expect("ref scroll max");
    assert_eq!(
        c_off.1.to_bits(),
        r_off.1.to_bits(),
        "{label}: scroll_y mismatch"
    );
    assert_eq!(
        c_max.1.to_bits(),
        r_max.1.to_bits(),
        "{label}: scroll_max mismatch"
    );

    let c_thumb = scrollbar_thumb(c_off.1, c_max.1, f64::from(vp_h));
    let r_thumb = scrollbar_thumb(r_off.1, r_max.1, f64::from(vp_h));
    assert_eq!(
        c_thumb.0.to_bits(),
        r_thumb.0.to_bits(),
        "{label}: thumb height ratio mismatch"
    );
    assert_eq!(
        c_thumb.1.to_bits(),
        r_thumb.1.to_bits(),
        "{label}: thumb position ratio mismatch"
    );

    for &yf in &[0.05_f32, 0.25, 0.5, 0.75, 0.95] {
        for &xf in &[0.15_f32, 0.5, 0.85] {
            let (x, y) = (vp_w * xf, vp_h * yf);
            let ch = culled.elements_at(x, y);
            let rh = reference.elements_at(x, y);
            assert_eq!(ch, rh, "{label}: hit targets diverged at ({x}, {y})");
        }
    }
}

pub(super) fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a crate::runtime::types::Node {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

#[derive(Clone)]
pub(super) struct ListState {
    pub(super) count: usize,
    pub(super) tick: u64,
    pub(super) direct_scroll: bool,
    pub(super) auto_row: Option<usize>,
    pub(super) input_row: Option<usize>,
    pub(super) edit: TextEdit,
}

fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
    let title_style = TextStyle::new(13.0, 500.0);
    let meta_style = TextStyle::new(12.0, 400.0);

    let make_row = |i: usize| {
        let bg = if i % 2 == 0 { ROW_A } else { ROW_B };
        if s.input_row == Some(i) {
            return row()
                .key(format!("row-{i}"))
                .w_full()
                .h(ROW_H)
                .px(12.0)
                .gap(10.0)
                .center_y()
                .fill(bg)
                .child(
                    text_input(&s.edit, title_style)
                        .key(format!("input-{i}"))
                        .grow(1.0)
                        .shrink()
                        .single_line()
                        .on_edit(|st: &mut ListState| &mut st.edit),
                );
        }
        let title = text(format!("Item {i:04} - steady harbor lantern"))
            .key(format!("title-{i}"))
            .font(title_style)
            .color(Color::WHITE)
            .grow(1.0)
            .shrink()
            .truncate();
        let meta = text(format!("slot-{} #{}", i % 97, s.tick))
            .key(format!("meta-{i}"))
            .font(meta_style)
            .color(Color::WHITE.alpha(0.65));
        let mut r = row()
            .key(format!("row-{i}"))
            .w_full()
            .px(12.0)
            .gap(10.0)
            .center_y()
            .fill(bg)
            .child(title)
            .child(meta);
        if s.auto_row != Some(i) {
            r = r.h(ROW_H);
        }
        r
    };

    let vp = if s.direct_scroll {
        col()
            .key("vp")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .children((0..s.count).map(make_row))
    } else {
        let content = col()
            .key("rows")
            .w_full()
            .children((0..s.count).map(make_row));
        col()
            .key("vp")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(content)
    };
    col().w_full().h_full().fill(BG).child(vp)
}

pub(super) fn paired_runtimes(
    state: ListState,
    viewport: (f32, f32),
) -> (Runtime<ListState>, Runtime<ListState>) {
    let mut culled = Runtime::new(state.clone(), list_view, viewport, Env::new(true, 2.0));
    let mut reference = Runtime::new(state, list_view, viewport, Env::new(true, 2.0));
    culled.set_paint_keep_strict(true);
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;
    culled.frame(0.0);
    reference.frame(0.0);
    (culled, reference)
}

#[test]
fn definite_height_wrapped_2k_list_parity_resize_scroll_and_deferred_text() {
    let state = ListState {
        count: ROW_COUNT,
        tick: 0,
        direct_scroll: false,
        auto_row: None,
        input_row: None,
        edit: TextEdit::new(""),
    };
    let (mut culled, mut reference) = paired_runtimes(state, (960.0, 760.0));

    // 1. Initial mount: bit-identical instances, scroll extent, thumb, and hit targets.
    assert!(
        !culled.core().commit.eager_scroll_cull.is_empty(),
        "2k definite-height list must cull"
    );
    assert_scroll_and_hits_parity(&culled, &reference, "vp", 960.0, 760.0, "initial mount");

    // Verify visible + overscan rows hold shaped text layouts while far offscreen rows hold 0.
    for i in 0..24 {
        let title = node_by_key(&culled, &format!("title-{i}"));
        let meta = node_by_key(&culled, &format!("meta-{i}"));
        assert!(
            title.text_layout().is_some(),
            "visible row {i} title must be shaped"
        );
        assert!(
            meta.text_layout().is_some(),
            "visible row {i} meta must be shaped"
        );
        assert!(!title.deferred_offscreen());
    }
    for i in 200..ROW_COUNT {
        let title = node_by_key(&culled, &format!("title-{i}"));
        let meta = node_by_key(&culled, &format!("meta-{i}"));
        assert!(
            title.text_layout().is_none(),
            "offscreen row {i} title must defer text_layout"
        );
        assert!(
            meta.text_layout().is_none(),
            "offscreen row {i} meta must defer text_layout"
        );
        assert!(title.deferred_offscreen());
        // Outer row geometry itself remains bit-exact!
        let k = format!("row-{i}");
        let ci = culled.tree.find_slot(|n| n.key.as_deref() == Some(k.as_str())).unwrap();
        let ri = reference.tree.find_slot(|n| n.key.as_deref() == Some(k.as_str())).unwrap();
        assert_eq!(
            culled.node_target(ci).map(f32::to_bits),
            reference.node_target(ri).map(f32::to_bits)
        );
    }

    // 2. Viewport width resize (960 <-> 1280): Relayout skips offscreen rows cleanly & matches bit-for-bit.
    for &w in &[1280.0_f32, 960.0, 1280.0] {
        culled.set_viewport((w, 760.0), 2.0);
        reference.set_viewport((w, 760.0), 2.0);
        culled.frame(DT);
        reference.frame(DT);
        assert_scroll_and_hits_parity(
            &culled,
            &reference,
            "vp",
            w,
            760.0,
            &format!("resize w={w}"),
        );
        assert!(
            culled.stats.layout_solver_visits < reference.stats.layout_solver_visits / 10,
            "resize w={w}: culled Taffy visits ({}) must be <10% of unculled ({})",
            culled.stats.layout_solver_visits,
            reference.stats.layout_solver_visits,
        );
        assert!(
            node_by_key(&culled, "title-1500").text_layout().is_none(),
            "offscreen row 1500 must remain deferred after resize"
        );
    }

    // 3. Scroll down to row 1,000 (y = 34,000 pt): newly-entering rows shape & paint on the same frame!
    let target_y = 1_000.0 * ROW_H;
    culled.update(|_, tx| tx.scroll_to_y("vp", target_y));
    reference.update(|_, tx| tx.scroll_to_y("vp", target_y));
    culled.frame(DT);
    reference.frame(DT);

    assert_scroll_and_hits_parity(
        &culled,
        &reference,
        "vp",
        1280.0,
        760.0,
        "scrolled to row 1000",
    );
    for i in 1_000..1_022 {
        let title = node_by_key(&culled, &format!("title-{i}"));
        let meta = node_by_key(&culled, &format!("meta-{i}"));
        assert!(
            title.text_layout().is_some(),
            "scrolled-in row {i} title must be shaped"
        );
        assert!(
            meta.text_layout().is_some(),
            "scrolled-in row {i} meta must be shaped"
        );
        assert!(!title.deferred_offscreen());
    }
    // Previously-visible rows well above the overscan window released their Parley layouts!
    for i in 10..40 {
        assert!(
            node_by_key(&culled, &format!("title-{i}"))
                .text_layout()
                .is_none(),
            "far-above row {i} must release NodeText::layout after scrolling down"
        );
    }

    // 4. Rebuild while scrolled at row 1,000: stays bit-identical & keeps offscreen text deferred.
    culled.update(|s, _| s.tick += 1);
    reference.update(|s, _| s.tick += 1);
    culled.frame(DT);
    reference.frame(DT);
    assert_scroll_and_hits_parity(
        &culled,
        &reference,
        "vp",
        1280.0,
        760.0,
        "rebuild at row 1000",
    );
    assert!(node_by_key(&culled, "title-1005").text_layout().is_some());
    assert!(node_by_key(&culled, "title-20").text_layout().is_none());
    assert!(node_by_key(&culled, "title-1900").text_layout().is_none());

    // 5. Scroll back up to row 0: top rows re-materialize cleanly with zero blank frames.
    culled.update(|_, tx| tx.scroll_to_y("vp", 0.0));
    reference.update(|_, tx| tx.scroll_to_y("vp", 0.0));
    culled.frame(DT);
    reference.frame(DT);

    assert_scroll_and_hits_parity(
        &culled,
        &reference,
        "vp",
        1280.0,
        760.0,
        "scrolled back to row 0",
    );
    for i in 0..22 {
        assert!(
            node_by_key(&culled, &format!("title-{i}"))
                .text_layout()
                .is_some()
        );
    }
    assert!(
        node_by_key(&culled, "title-1000").text_layout().is_none(),
        "row 1000 must release NodeText::layout after scrolling back to top"
    );
}

#[test]
fn direct_scroll_children_definite_height_culls_and_matches_unculled() {
    // Keep paint culling inside the 0.30 * vp_h mandatory band so a 2 ms outward-overscan yield cannot lag spatial `cull_local_rect` (0.50 * vp_h + 2 px).
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let state = ListState {
        count: 500,
        tick: 0,
        direct_scroll: true,
        auto_row: None,
        input_row: None,
        edit: TextEdit::new(""),
    };
    let (mut culled, mut reference) = paired_runtimes(state, (960.0, 600.0));

    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert_scroll_and_hits_parity(&culled, &reference, "vp", 960.0, 600.0, "direct initial");
    assert!(node_by_key(&culled, "title-400").text_layout().is_none());

    culled.update(|_, tx| {
        tx.instant();
        tx.scroll_into_view("row-400");
    });
    reference.update(|_, tx| {
        tx.instant();
        tx.scroll_into_view("row-400");
    });
    culled.frame(DT);
    reference.frame(DT);
    assert_scroll_and_hits_parity(
        &culled,
        &reference,
        "vp",
        960.0,
        600.0,
        "direct scroll_into_view",
    );
    assert!(node_by_key(&culled, "title-400").text_layout().is_some());
}

#[test]
fn focused_input_inside_offscreen_row_is_never_deferred() {
    let mut edit = TextEdit::new("offscreen focused text");
    edit.focused = true;
    let state = ListState {
        count: 600,
        tick: 0,
        direct_scroll: false,
        auto_row: None,
        input_row: Some(450),
        edit,
    };
    let (culled, reference) = paired_runtimes(state, (960.0, 600.0));

    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert_scroll_and_hits_parity(
        &culled,
        &reference,
        "vp",
        960.0,
        600.0,
        "offscreen focused input",
    );

    let inp = node_by_key(&culled, "input-450");
    assert!(
        !inp.deferred_offscreen(),
        "focused input row must be pinned"
    );
    assert!(
        inp.text_layout().is_some(),
        "focused input in offscreen row must keep shaped layout"
    );
    // Unpinned neighbors around row 450 are still deferred.
    assert!(node_by_key(&culled, "title-440").text_layout().is_none());
    assert!(node_by_key(&culled, "title-460").text_layout().is_none());
}

#[test]
fn auto_height_row_fails_closed_cleanly() {
    let state = ListState {
        count: 300,
        tick: 0,
        direct_scroll: false,
        auto_row: Some(150),
        input_row: None,
        edit: TextEdit::new(""),
    };
    let (culled, reference) = paired_runtimes(state, (960.0, 600.0));

    assert!(
        culled.core().commit.eager_scroll_cull.is_empty(),
        "list containing an Auto-height row must fail closed"
    );
    assert_scroll_and_hits_parity(
        &culled,
        &reference,
        "vp",
        960.0,
        600.0,
        "auto-height fail closed",
    );
    assert!(node_by_key(&culled, "title-299").text_layout().is_some());
}

#[test]
fn a11y_activation_materializes_all_deferred_rows() {
    let state = ListState {
        count: 300,
        tick: 0,
        direct_scroll: false,
        auto_row: None,
        input_row: None,
        edit: TextEdit::new(""),
    };
    let (mut culled, mut reference) = paired_runtimes(state, (960.0, 600.0));
    assert!(node_by_key(&culled, "title-290").text_layout().is_none());

    culled.a11y_activate("test");
    let _ = culled.a11y_update();
    assert!(
        node_by_key(&culled, "title-290").text_layout().is_some(),
        "a11y activation must materialize all deferred offscreen rows"
    );
    let idx_c = culled
        .core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some("title-290"))
        .expect("culled title-290");
    let idx_r = reference
        .core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some("title-290"))
        .expect("ref title-290");
    let c_drawn = culled.core().paint.drawn[idx_c];
    let r_drawn = reference.core().paint.drawn[idx_r];
    assert!(
        c_drawn[2] > 0.0 && c_drawn[3] > 0.0,
        "a11y activation must immediately sync non-zero paint.drawn bounds: {c_drawn:?}"
    );
    assert!(
        (0..4).all(|k| (c_drawn[k] - r_drawn[k]).abs() <= 1.0),
        "immediate post-a11y drawn bounds mismatch: {c_drawn:?} vs {r_drawn:?}"
    );
    culled.frame(DT);
    reference.frame(DT);
    assert!(culled.core().commit.eager_scroll_cull.is_empty());
    assert!(node_by_key(&culled, "title-290").text_layout().is_some());
    assert_scroll_and_hits_parity(&culled, &reference, "vp", 960.0, 600.0, "post-a11y");
}
#[test]
fn cache_hit_rebuild_after_half_viewport_scroll_leaves_zero_blank_rows() {
    let state = ListState {
        count: ROW_COUNT,
        tick: 0,
        direct_scroll: false,
        auto_row: None,
        input_row: None,
        edit: TextEdit::new(""),
    };
    let (mut culled, mut reference) = paired_runtimes(state, (960.0, 760.0));
    assert!(!culled.core().commit.eager_scroll_cull.is_empty());

    // Scroll down half a viewport (still inside initial 1x overscan [0, 1520]), then force an
    // unchanged-content rebuild (`invalidate` with identical styles/text).
    let half_vp = 380.0_f32;
    culled.update(|_, tx| tx.scroll_to_y("vp", half_vp));
    reference.update(|_, tx| tx.scroll_to_y("vp", half_vp));
    culled.frame(DT);
    reference.frame(DT);

    culled.invalidate();
    reference.invalidate();
    culled.frame(DT);
    reference.frame(DT);
    assert_scroll_and_hits_parity(
        &culled,
        &reference,
        "vp",
        960.0,
        760.0,
        "cache-hit rebuild after half-vp scroll",
    );

    // Newly-active overscan rows (y in 1520..1900, rows 45..55) MUST have real solved layouts & text.
    for i in 45..55 {
        let title = node_by_key(&culled, &format!("title-{i}"));
        assert!(
            !title.deferred_offscreen(),
            "row {i} in new overscan window must not stay deferred"
        );
        assert!(
            { let (tw, th) = culled.node_size(title); tw > 0.0 && th > 0.0 },
            "row {i} title must have non-zero laid-out size"
        );
        assert!(
            title.text_layout().is_some(),
            "row {i} title must have shaped text_layout"
        );
    }

    // Scrolling directly onto row 48 must paint bit-identically with zero blank rows.
    let jump_y = 48.0 * ROW_H;
    culled.update(|_, tx| tx.scroll_to_y("vp", jump_y));
    reference.update(|_, tx| tx.scroll_to_y("vp", jump_y));
    culled.frame(DT);
    reference.frame(DT);
    assert_scroll_and_hits_parity(
        &culled,
        &reference,
        "vp",
        960.0,
        760.0,
        "scroll into newly-active band",
    );
}

#[test]
fn negative_margin_row_fails_closed_cleanly() {
    fn neg_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let rows = (0..200usize).map(|i| {
            let mut r = row()
                .key(format!("row-{i}"))
                .w_full()
                .h(ROW_H)
                .fill(if i % 2 == 0 { ROW_A } else { ROW_B })
                .child(
                    text(format!("Row {i}"))
                        .key(format!("title-{i}"))
                        .font(style)
                        .color(Color::WHITE),
                );
            if i == 100 {
                r = r.mb(-3100.0);
            }
            r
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

    let mut culled = Runtime::new((), neg_view, (960.0, 600.0), Env::new(true, 2.0));
    let mut reference = Runtime::new((), neg_view, (960.0, 600.0), Env::new(true, 2.0));
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;
    culled.frame(0.0);
    reference.frame(0.0);

    assert!(
        culled.core().commit.eager_scroll_cull.is_empty(),
        "negative margin row must fail closed"
    );
    assert_scroll_and_hits_parity(
        &culled,
        &reference,
        "vp",
        960.0,
        600.0,
        "negative margin fail closed",
    );
    assert!(node_by_key(&culled, "title-199").text_layout().is_some());
}

#[test]
fn fractional_vertical_margin_matches_taffy_zero_ulp() {
    fn frac_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let rows = (0..300usize).map(|i| {
            row()
                .key(format!("row-{i}"))
                .w_full()
                .h(ROW_H)
                .my(0.1)
                .fill(if i % 2 == 0 { ROW_A } else { ROW_B })
                .child(
                    text(format!("Frac {i}"))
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

    let mut culled = Runtime::new((), frac_view, (960.0, 600.0), Env::new(true, 2.0));
    let mut reference = Runtime::new((), frac_view, (960.0, 600.0), Env::new(true, 2.0));
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;
    culled.frame(0.0);
    reference.frame(0.0);

    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert_scroll_and_hits_parity(
        &culled,
        &reference,
        "vp",
        960.0,
        600.0,
        "fractional my(0.1) 0-ULP",
    );
    for i in 0..300 {
        let k = format!("row-{i}");
        assert_eq!(
            culled.node_target(culled.tree.find_slot(|n| n.key.as_deref() == Some(k.as_str())).unwrap()).map(f32::to_bits),
            reference.node_target(reference.tree.find_slot(|n| n.key.as_deref() == Some(k.as_str())).unwrap()).map(f32::to_bits),
            "row {i} target must be 0-ULP bit-identical to Taffy"
        );
    }
}

#[test]
fn offset_translated_row_into_viewport_stays_materialized() {
    fn offset_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let rows = (0..300usize).map(|i| {
            let mut r = row()
                .key(format!("row-{i}"))
                .w_full()
                .h(ROW_H)
                .fill(if i % 2 == 0 { ROW_A } else { ROW_B })
                .child(
                    text(format!("Row {i}"))
                        .key(format!("title-{i}"))
                        .font(style)
                        .color(Color::WHITE),
                );
            if i == 100 {
                r = r.offset(0.0, -3300.0);
            }
            r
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

    let mut culled = Runtime::new((), offset_view, (960.0, 600.0), Env::new(true, 2.0));
    let mut reference = Runtime::new((), offset_view, (960.0, 600.0), Env::new(true, 2.0));
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;
    culled.frame(0.0);
    reference.frame(0.0);

    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    let shifted_title = node_by_key(&culled, "title-100");
    assert!(
        !shifted_title.deferred_offscreen(),
        "offset-translated row must be pinned"
    );
    assert!(
        shifted_title.text_layout().is_some(),
        "offset-translated row text must be shaped"
    );
    assert!(node_by_key(&culled, "title-200").text_layout().is_none());
    assert_scroll_and_hits_parity(
        &culled,
        &reference,
        "vp",
        960.0,
        600.0,
        "offset translated row",
    );
}

#[test]
fn offscreen_focusable_button_remains_reachable_via_tx_focus() {
    fn focus_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let rows = (0..300usize).map(|i| {
            let mut r = row()
                .key(format!("row-{i}"))
                .w_full()
                .h(ROW_H)
                .px(12.0)
                .center_y()
                .fill(if i % 2 == 0 { ROW_A } else { ROW_B })
                .child(
                    text(format!("Row {i}"))
                        .key(format!("title-{i}"))
                        .font(style)
                        .color(Color::WHITE),
                );
            if i == 250 {
                r = r.child(
                    row()
                        .key("btn-250")
                        .focusable(true)
                        .px(8.0)
                        .h(24.0)
                        .child(text("Action").font(style).color(Color::WHITE)),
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
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(col().w_full().children(rows)),
        )
    }

    let mut culled = Runtime::new((), focus_view, (960.0, 600.0), Env::new(true, 2.0));
    let mut reference = Runtime::new((), focus_view, (960.0, 600.0), Env::new(true, 2.0));
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;
    culled.frame(0.0);
    reference.frame(0.0);

    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert!(node_by_key(&culled, "title-200").text_layout().is_none());

    culled.update(|_, tx| tx.focus("btn-250", true));
    reference.update(|_, tx| tx.focus("btn-250", true));
    culled.frame(DT);
    reference.frame(DT);

    let c_focus = culled.core().kbd.focus.path().map(str::to_owned);
    let r_focus = reference.core().kbd.focus.path().map(str::to_owned);
    assert_eq!(
        c_focus, r_focus,
        "Tx::focus must reach offscreen focusable button"
    );
    assert!(c_focus.as_deref().is_some_and(|p| p.ends_with("btn-250")));
}

#[test]
fn offscreen_highlight_reveal_materializes_and_scrolls_into_view() {
    fn hl_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let rows = (0..500usize).map(|i| {
            let mut label = text(format!("Find target row {i:04}"))
                .key(format!("title-{i}"))
                .font(style)
                .color(Color::WHITE);
            if i == 400 {
                label = label.text_highlight(crate::TextHighlight::new(0..4, ROW_B).key("hl-400"));
            }
            row()
                .key(format!("row-{i}"))
                .w_full()
                .h(ROW_H)
                .px(12.0)
                .center_y()
                .fill(if i % 2 == 0 { ROW_A } else { ROW_B })
                .child(label)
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

    // Keep paint culling inside the 0.30 * vp_h mandatory band so a 2 ms outward-overscan yield cannot lag spatial `cull_local_rect` (0.50 * vp_h + 2 px).
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let mut culled = Runtime::new((), hl_view, (960.0, 600.0), Env::new(true, 2.0));
    let mut reference = Runtime::new((), hl_view, (960.0, 600.0), Env::new(true, 2.0));
    reference
        .core_mut()
        .commit
        .eager_scroll_cull
        .disable_for_test = true;
    culled.frame(0.0);
    reference.frame(0.0);

    assert!(!culled.core().commit.eager_scroll_cull.is_empty());
    assert!(node_by_key(&culled, "title-400").text_layout().is_none());

    culled.update(|_, tx| {
        tx.instant();
        tx.scroll_into_view("hl-400");
    });
    reference.update(|_, tx| {
        tx.instant();
        tx.scroll_into_view("hl-400");
    });
    culled.frame(DT);
    reference.frame(DT);

    assert!(node_by_key(&culled, "title-400").text_layout().is_some());
    assert_scroll_and_hits_parity(&culled, &reference, "vp", 960.0, 600.0, "highlight reveal");
}
