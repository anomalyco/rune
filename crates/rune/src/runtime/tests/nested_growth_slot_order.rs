//! Per-frame mathematical verification of 3-tier nested growth stacks under inverted sparse
//! `SlotId`s (timeline -> group `rows` -> file card `files-shown` -> inline diff item with
//! `fold_glide`, `ride_bottom`, `growth_card`, and `sticky_top`).
//!
//! Covers:
//! 1. Bottom-pinned anchors (`working`, `below-0`, `below-last`): 0 px drift and 0 reversals on
//!    every frame across expand, collapse, `dt = 0`, and variable `dt`.
//! 2. Diff header and rows above the fold: monotonic motion (0 reversals), rigid spacing between
//!    `above` and `diff-head`, and 0 px snap when `OpeningTail` drops its top feather and
//!    `ride_bottom` at fractional scales.
//! 3. Diff body lines: 0 px stationary drift while bottom-anchored (`ride_bottom`) during expand,
//!    0 px relative drift to `diff-head` while top-anchored during collapse, and clip containment
//!    within `diff-content`.
//! 4. Sticky outer `group-head`: `y_sticky == clamp(max(0, y_group), y_group, y_group + h - 28)`
//!    with zero 1-frame lag on stick/unstick and during outer-group collapse with the inner diff
//!    expanded.
//! 5. Mid-flight reversals (expand -> collapse and collapse -> expand before settle) and `H_k`
//!    crossing `V` (non-overflow <-> overflow).
//! 6. Both `spatial = true` and `spatial = false` with `set_paint_keep_strict(true)`, plus a
//!    pre-existing `ride_bottom` footer preserving 0 px stability across fractional-pixel growth.

use super::*;
use crate::el::{row, text};
use crate::render::{Instance, Kind, SpatialNode};

const FOLD: Spring = Spring::new(0.20, 0.0);
const SCALES: [f32; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];
const VP_H: f32 = 900.0;
const GROUP_HDR_H: f32 = 28.0;
const DIFF_LINES: usize = 23;
const DIFF_ROW_H: f32 = 24.0;
const VAR_DTS: [f64; 5] = [1.0 / 165.0, 1.0 / 165.0, 2.0 / 165.0, 1.0 / 165.0, 3.0 / 165.0];

// Distinct RGB tags (0/1 corners are invariant under sRGB <-> linear conversion).
const C_WORKING: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const C_BELOW0: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const C_BELOWL: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const C_DHDR: Color = Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };
const C_ABOVE: Color = Color { r: 1.0, g: 0.0, b: 1.0, a: 1.0 };
const C_OUTER: Color = Color { r: 0.0, g: 1.0, b: 1.0, a: 1.0 };
const C_DLINE_TOP: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const C_DLINE_BOT: Color = Color { r: 0.5, g: 0.0, b: 0.5, a: 1.0 };

#[derive(Clone, Copy)]
struct Model {
    dummy_prefix: usize,
    history_h: f32,
    below_pad: f32,
    group_open: bool,
    group_closing: bool,
    group_ride_bottom: bool,
    mount_files: bool,
    diff_open: bool,
    diff_closing: bool,
    diff_ride_bottom: bool,
    diff_top_feather: f32,
    diff_extra_h: f32,
}

fn growth_spec() -> GrowthSpec {
    GrowthSpec {
        spring: FOLD,
        edge: crate::StreamEdge { word_fade: 0.0, ..crate::edge::FEATHER },
    }
}

fn build_file_item(m: &Model) -> El {
    let show_body = m.diff_open || m.diff_closing;
    let trigger = row()
        .key("diff-trigger")
        .w_full()
        .h(32.0)
        .center_y()
        .fill(Color::BLACK)
        .child(text("H").key("diff-hdr-txt").color(C_DHDR));
    let mut header = row().key("diff-head").w_full().fill(Color::BLACK).child(trigger);
    if show_body {
        header = header.sticky_top(38.0);
    }
    let mut out = col().key("diff-item").w_full().child(header);
    if show_body {
        let mut lines = col().key("diff-lines").w_full();
        for i in 0..DIFF_LINES {
            let tag = if i == 2 {
                Some(("dl-top", C_DLINE_TOP))
            } else if i == DIFF_LINES - 1 {
                Some(("dl-bot", C_DLINE_BOT))
            } else {
                None
            };
            let mut r = row().key(format!("dl-{i}")).w_full().h(DIFF_ROW_H).center_y();
            if let Some((k, c)) = tag {
                r = r.child(text("X").key(k).color(c));
            }
            lines = lines.child(r);
        }
        if m.diff_extra_h > 0.0 {
            lines = lines.child(el().key("dl-extra").w_full().h(m.diff_extra_h));
        }
        let mut inner_tail = col().key("diff-tail").w_full();
        if m.diff_ride_bottom {
            inner_tail = inner_tail.ride_bottom(f32::NEG_INFINITY);
        }
        let body = col().key("diff-body").w_full().child(inner_tail.child(lines));
        let inner = if m.diff_top_feather > 0.0 {
            body.clip_fade_linear(0.0, m.diff_top_feather, 0.0, 0.0)
        } else {
            body.clip_soft(0.0)
        }
        .growth_card(1.0, 0.0);
        let section = col()
            .key("diff-content")
            .w_full()
            .mt(-1.0)
            .fill(Color::BLACK)
            .clip_soft(0.0)
            .growth_card(0.0, 0.0)
            .padding(1.0)
            .transition(Transition::none())
            .child(inner);
        let slot = if m.diff_closing {
            col().key("body-slot").w_full().h(0.0).child(section)
        } else {
            col().key("body-slot").w_full().child(section)
        };
        out = out.child(slot);
    }
    let out = out.fold_glide(FOLD).fold_feather(0.0);
    if m.diff_closing { out.clip_soft(0.0) } else { out }
}

fn build_group(m: &Model) -> El {
    let show = m.group_open || m.group_closing;
    let mut hdr = row()
        .key("group-head")
        .w_full()
        .h(GROUP_HDR_H)
        .center_y()
        .fill(Color::BLACK)
        .child(text("G").key("group-hdr-txt").color(C_OUTER));
    if show {
        hdr = hdr.sticky_top(0.0);
    }
    let mut root = col().key("group-wrap").w_full().child(hdr);
    if show {
        let mut rows = col()
            .key("group-rows")
            .w_full()
            .transition(Transition::none())
            .whole_rows()
            .growth(growth_spec());
        for i in 0..10 {
            let mut r = row().w_full().h(32.0).center_y();
            if i == 9 {
                r = r.child(text("A").key("above-txt").color(C_ABOVE));
            }
            rows = rows.child(
                col()
                    .key(format!("above-{i}"))
                    .w_full()
                    .fold_glide(FOLD)
                    .fold_feather(16.0)
                    .child(r),
            );
        }
        if m.mount_files {
            let files_shown = col()
                .key("files-shown")
                .w_full()
                .transition(Transition::none())
                .whole_rows()
                .growth(growth_spec())
                .child(build_file_item(m));
            let step = col()
                .key("files-step")
                .w_full()
                .pt(8.0)
                .fold_glide(FOLD)
                .fold_feather(16.0)
                .child(col().key("content").w_full().child(files_shown));
            rows = rows.child(step);
        }
        for i in 0..4 {
            let mut r = row().w_full().h(32.0).center_y();
            if i == 0 {
                r = r.child(text("B").key("below0-txt").color(C_BELOW0));
            } else if i == 3 {
                r = r.child(text("L").key("belowL-txt").color(C_BELOWL));
            }
            rows = rows.child(
                col()
                    .key(format!("below-{i}"))
                    .w_full()
                    .pt(4.0)
                    .fold_glide(FOLD)
                    .fold_feather(16.0)
                    .child(r),
            );
        }
        let mut steps = col()
            .key("steps")
            .w_full()
            .pt(10.0)
            .pb(6.0 + m.below_pad)
            .transition(Transition::none())
            .child(rows);
        if m.group_ride_bottom {
            steps = steps.ride_bottom(f32::NEG_INFINITY);
        }
        let clip = col().key("tail-clip").w_full().transition(Transition::none()).child(steps);
        let held = if m.group_open {
            col().key("steps-box").w_full().transition(Transition::none()).child(clip)
        } else {
            col().key("steps-box").w_full().h(0.0).transition(Transition::none()).child(clip)
        };
        root = root.child(held);
    }
    let outer = col()
        .w_full()
        .fold_glide(FOLD)
        .fold_feather(if m.group_closing { 16.0 } else { 0.0 })
        .child(root);
    if m.group_closing { outer.clip_soft(0.0) } else { outer }
}

fn view(m: &Model, _: &mut Cx<Model>) -> El {
    let mc = *m;
    let mut d = col().key("dummy").w_full().h(0.0);
    for i in 0..m.dummy_prefix {
        d = d.child(el().key(format!("d-{i}")).h(0.0));
    }
    // Keep enough live ballast nodes so freeing 16 prefix slots stays below the compaction
    // threshold and recycles low `SlotId`s into newly mounted inner growth stacks.
    for i in 0..80 {
        d = d.child(el().key(format!("ballast-{i}")).h(0.0));
    }
    let keys = ["history", "user", "group", "working"];
    let timeline = col()
        .key("timeline")
        .w_full()
        .whole_rows()
        .growth(growth_spec())
        .virtual_rows(
            keys.len(),
            120.0,
            move |_: &Model, i| keys[i].into(),
            move |_: &Model, i| match i {
                0 => el().w_full().h(mc.history_h),
                1 => col().w_full().h(160.0).fill(Color::BLACK),
                2 => build_group(&mc),
                _ => row()
                    .w_full()
                    .h(36.0)
                    .center_y()
                    .child(text("W").key("working-txt").color(C_WORKING)),
            },
        );
    col().key("root").size(600.0, 960.0).child(d).child(
        col()
            .key("vp")
            .size(600.0, VP_H)
            .scroll(ScrollSpec::stick_bottom())
            .child(timeline),
    )
}

fn slot_of_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .walk_nodes()
        .find(|(_, n)| n.key.as_deref() == Some(key))
        .map(|(i, _)| i)
        .unwrap_or_else(|| panic!("missing node `{key}`"))
}

fn find_rect(els: &[crate::ElementInfo], key: &str) -> Option<[f32; 4]> {
    els.iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| e.rect)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    find_rect(&rt.elements(), key)
}

fn resolve(nodes: &[SpatialNode], i: &Instance) -> ([f32; 4], [f32; 4]) {
    let Some(n) = (i.spatial_id() != 0).then(|| nodes.get(usize::from(i.spatial_id()))).flatten() else {
        return (i.rect, i.clip);
    };
    let [dx, dy] = n.offset;
    let r = [i.rect[0] + dx, i.rect[1] + dy, i.rect[2], i.rect[3]];
    let c = [
        (i.clip[0] + dx).max(n.clip[0]),
        (i.clip[1] + dy).max(n.clip[1]),
        (i.clip[2] + dx).min(n.clip[2]),
        (i.clip[3] + dy).min(n.clip[3]),
    ];
    (r, c)
}

fn glyph_rect_clip<S: 'static>(rt: &Runtime<S>, tag: Color) -> Option<([f32; 4], [f32; 4])> {
    let nodes = rt.spatial_nodes();
    let is_match = |f: [f32; 4]| {
        if tag.r == 0.5 {
            f[0] > 0.1 && f[0] < 0.8 && f[1] < 0.05 && f[2] > 0.1 && f[2] < 0.8
        } else {
            (f[0] - tag.r).abs() < 0.05 && (f[1] - tag.g).abs() < 0.05 && (f[2] - tag.b).abs() < 0.05
        }
    };
    rt.instances
        .iter()
        .filter(|i| i.kind() == Some(Kind::Glyph) && is_match(i.fill))
        .map(|i| resolve(nodes, i))
        .find(|(r, c)| r[1] + r[3] > c[1] && r[1] < c[3])
}

fn glyph_y<S: 'static>(rt: &Runtime<S>, tag: Color) -> Option<f32> {
    glyph_rect_clip(rt, tag).map(|(r, _)| r[1])
}

fn make_inverted_rt(scale: f32, spatial: bool, history_h: f32, below_pad: f32) -> Runtime<Model> {
    let init = Model {
        dummy_prefix: 32,
        history_h,
        below_pad,
        group_open: false,
        group_closing: false,
        group_ride_bottom: false,
        mount_files: false,
        diff_open: false,
        diff_closing: false,
        diff_ride_bottom: false,
        diff_top_feather: 0.0,
        diff_extra_h: 0.0,
    };
    let mut rt = Runtime::new(init, view, (600.0, 960.0), Env::new(true, scale));
    rt.set_spatial_nodes_enabled(spatial);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    // Free dummy slots 16..32 first for `group-rows`, then 0..16 for `files-shown`, yielding
    // strictly inverted sparse `SlotId`s: `files-shown < group-rows < timeline`.
    rt.update(|m, tx| { m.dummy_prefix = 16; tx.instant(); });
    rt.frame(0.0);
    rt.update(|m, tx| { m.group_open = true; tx.instant(); });
    rt.frame(0.0);
    rt.update(|m, tx| { m.dummy_prefix = 0; tx.instant(); });
    rt.frame(0.0);
    rt.update(|m, tx| { m.mount_files = true; tx.instant(); });
    rt.frame(0.0);
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    let s_tl = slot_of_key(&rt, "timeline");
    let s_gr = slot_of_key(&rt, "group-rows");
    let s_fs = slot_of_key(&rt, "files-shown");
    assert!(
        s_fs < s_gr && s_gr < s_tl,
        "expected inverted sparse SlotIds (files-shown < group-rows < timeline), got {s_fs}, {s_gr}, {s_tl}"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
    rt
}

fn assert_sticky_exact_in(els: &[crate::ElementInfo], scale: f32, ctx: &str) {
    if let (Some(gh), Some(gr)) = (find_rect(els, "group-head"), find_rect(els, "group")) {
        let expected = gr[1].max(0.0).min((gr[1] + gr[3] - GROUP_HDR_H).max(gr[1]));
        let err_px = (gh[1] - expected).abs() * scale;
        assert!(err_px <= 1e-3, "{ctx}: sticky group-head y={} expected={expected} (err={err_px} px)", gh[1]);
    }
}

fn assert_diff_clip_contained_in(rt: &Runtime<Model>, els: &[crate::ElementInfo], scale: f32, ctx: &str) {
    let Some(item) = find_rect(els, "diff-item") else { return };
    let item_top_px = item[1] * scale - 1.0;
    let item_bot_px = (item[1] + item[3]) * scale + 1.0;
    for tag in [C_DLINE_TOP, C_DLINE_BOT] {
        if let Some((_, c)) = glyph_rect_clip(rt, tag) {
            assert!(
                c[1] >= item_top_px && c[3] <= item_bot_px,
                "{ctx}: diff glyph clip [{}, {}] escapes diff-item [{item_top_px}, {item_bot_px}]",
                c[1], c[3]
            );
        }
    }
}

fn run_expand_handoff_collapse(scale: f32, spatial: bool, label: &str, dts: &[f64], below_pad: f32) {
    let mut rt = make_inverted_rt(scale, spatial, 1200.0, below_pad);
    let w0 = glyph_y(&rt, C_WORKING).expect("working glyph");
    let b0 = glyph_y(&rt, C_BELOW0).expect("below-0 glyph");
    let bl0 = glyph_y(&rt, C_BELOWL).expect("below-last glyph");
    let b0_rect = rect_of(&rt, "below-0").expect("below-0 rect")[1];
    let bl0_rect = rect_of(&rt, "below-3").expect("below-3 rect")[1];
    let abv_gap0 = glyph_y(&rt, C_DHDR).unwrap() - glyph_y(&rt, C_ABOVE).unwrap();

    // 1. Expand (bottom-anchored `OpeningTail` with `ride_bottom` and top feather).
    rt.update(|m, tx| {
        m.diff_open = true;
        m.diff_ride_bottom = true;
        m.diff_top_feather = 16.0;
        tx.animated();
    });
    let mut prev_dh = glyph_y(&rt, C_DHDR).unwrap();
    let mut dl_bot_base: Option<f32> = None;
    let mut dl_top_base: Option<f32> = None;
    let mut t = 0.0;
    let mut k = 0usize;
    while t < 0.42 {
        // Exercise `dt = 0` on the commit frame and once mid-flight (frame 5).
        let dt = if k == 0 || k == 5 { 0.0 } else { dts[k % dts.len()] };
        rt.frame(dt);
        t += dt;
        let ctx = format!("expand s={scale} sp={spatial} {label} pad={below_pad} k={k}");
        assert_eq!(glyph_y(&rt, C_WORKING), Some(w0), "{ctx}: working drifted");
        assert_eq!(glyph_y(&rt, C_BELOW0), Some(b0), "{ctx}: below-0 drifted");
        assert_eq!(glyph_y(&rt, C_BELOWL), Some(bl0), "{ctx}: below-last drifted");
        let els = rt.elements();
        assert!((find_rect(&els, "below-0").unwrap()[1] - b0_rect).abs() * scale <= 1e-3, "{ctx}: below-0 rect drifted");
        assert!((find_rect(&els, "below-3").unwrap()[1] - bl0_rect).abs() * scale <= 1e-3, "{ctx}: below-3 rect drifted");
        let dh = glyph_y(&rt, C_DHDR).expect("diff-head glyph");
        assert!(dh <= prev_dh + 1e-4, "{ctx}: diff-head reversed downward {prev_dh} -> {dh}");
        prev_dh = dh;
        if let Some(abv) = glyph_y(&rt, C_ABOVE) {
            assert!(((dh - abv) - abv_gap0).abs() <= 1e-3, "{ctx}: above/diff-head gap changed");
        }
        if let Some(db) = glyph_y(&rt, C_DLINE_BOT) {
            let base = *dl_bot_base.get_or_insert(db);
            assert_eq!(db, base, "{ctx}: bottom-riding diff line drifted");
        }
        if let Some(dt_y) = glyph_y(&rt, C_DLINE_TOP) {
            let base = *dl_top_base.get_or_insert(dt_y);
            assert_eq!(dt_y, base, "{ctx}: top bottom-riding diff line drifted");
        }
        assert_sticky_exact_in(&els, scale, &ctx);
        assert_diff_clip_contained_in(&rt, &els, scale, &ctx);
        assert_eq!(rt.paint_keep_mismatches(), 0, "{ctx}: PaintKeep mismatch");
        k += 1;
    }

    // 2. Settle and drop top feather + `ride_bottom` (`OpeningTail -> Open` handoff).
    for _ in 0..15 {
        rt.frame(1.0 / 60.0);
    }
    let dl_top_settled = glyph_y(&rt, C_DLINE_TOP).expect("dl-top settled");
    let dl_bot_settled = glyph_y(&rt, C_DLINE_BOT).expect("dl-bot settled");
    let dh_settled = glyph_y(&rt, C_DHDR).expect("dh settled");
    rt.update(|m, tx| { m.diff_top_feather = 0.0; tx.instant(); });
    rt.frame(0.0);
    assert_eq!(glyph_y(&rt, C_DLINE_TOP), Some(dl_top_settled), "s={scale} sp={spatial} pad={below_pad}: feather drop snapped dl-top");
    assert_eq!(glyph_y(&rt, C_DLINE_BOT), Some(dl_bot_settled), "s={scale} sp={spatial} pad={below_pad}: feather drop snapped dl-bot");
    rt.update(|m, tx| { m.diff_ride_bottom = false; tx.instant(); });
    rt.frame(0.0);
    assert_eq!(glyph_y(&rt, C_DLINE_TOP), Some(dl_top_settled), "s={scale} sp={spatial} pad={below_pad}: ride_bottom drop snapped dl-top");
    assert_eq!(glyph_y(&rt, C_DLINE_BOT), Some(dl_bot_settled), "s={scale} sp={spatial} pad={below_pad}: ride_bottom drop snapped dl-bot");
    assert_eq!(glyph_y(&rt, C_DHDR), Some(dh_settled), "s={scale} sp={spatial} pad={below_pad}: ride_bottom drop snapped dhdr");
    assert_eq!(glyph_y(&rt, C_BELOW0), Some(b0));
    assert_eq!(glyph_y(&rt, C_WORKING), Some(w0));
    assert!(rt.motion.ride_phase_base.is_empty(), "ride_phase_base must prune once ride_bottom is removed");

    // 3. Collapse (top-anchored).
    let rel0 = dl_top_settled - dh_settled;
    rt.update(|m, tx| {
        m.diff_open = false;
        m.diff_closing = true;
        tx.animated();
    });
    let mut prev_dh = dh_settled;
    let mut tc = 0.0;
    let mut kc = 0usize;
    while tc < 0.42 {
        let dt = if kc == 0 || kc == 5 { 0.0 } else { dts[kc % dts.len()] };
        rt.frame(dt);
        tc += dt;
        let ctx = format!("collapse s={scale} sp={spatial} {label} pad={below_pad} k={kc}");
        assert_eq!(glyph_y(&rt, C_WORKING), Some(w0), "{ctx}: working drifted");
        assert_eq!(glyph_y(&rt, C_BELOW0), Some(b0), "{ctx}: below-0 drifted");
        assert_eq!(glyph_y(&rt, C_BELOWL), Some(bl0), "{ctx}: below-last drifted");
        let dh = glyph_y(&rt, C_DHDR).expect("diff-head glyph");
        assert!(dh >= prev_dh - 1e-4, "{ctx}: diff-head reversed upward {prev_dh} -> {dh}");
        prev_dh = dh;
        if let Some(dt_y) = glyph_y(&rt, C_DLINE_TOP) {
            assert!(((dt_y - dh) - rel0).abs() <= 1e-3, "{ctx}: diff line detached from header");
        }
        let els = rt.elements();
        assert_sticky_exact_in(&els, scale, &ctx);
        assert_diff_clip_contained_in(&rt, &els, scale, &ctx);
        assert_eq!(rt.paint_keep_mismatches(), 0, "{ctx}: PaintKeep mismatch");
        kc += 1;
    }
}

fn run_rates(scale: f32, spatial: bool) {
    let rates: &[(&str, &[f64])] = if spatial {
        &[
            ("60Hz", &[1.0 / 60.0]),
            ("120Hz", &[1.0 / 120.0]),
            ("144Hz", &[1.0 / 144.0]),
            ("var", &VAR_DTS),
        ]
    } else {
        &[("60Hz", &[1.0 / 60.0]), ("144Hz", &[1.0 / 144.0]), ("var", &VAR_DTS)]
    };
    for &(label, dts) in rates {
        run_expand_handoff_collapse(scale, spatial, label, dts, 0.0);
    }
}

fn run_handoff_phases(scale: f32) {
    // Sweep sub-pixel bottom offsets so every fractional scale crosses a 0.5 px rounding boundary.
    for &pad in &[0.0_f32, 0.25, 0.5, 0.75, 1.0, 1.3] {
        run_expand_handoff_collapse(scale, true, "60Hz", &[1.0 / 60.0], pad);
    }
}

fn run_reversals_and_outer_collapse(scale: f32) {
    for &spatial in &[true, false] {
        let mut rt = make_inverted_rt(scale, spatial, 1200.0, 0.0);
        let w0 = glyph_y(&rt, C_WORKING).unwrap();
        let b0 = glyph_y(&rt, C_BELOW0).unwrap();
        let bl0 = glyph_y(&rt, C_BELOWL).unwrap();

        // Expand -> reverse collapse at 0.08 s -> reverse expand at 0.16 s -> settle.
        rt.update(|m, tx| {
            m.diff_open = true;
            m.diff_ride_bottom = true;
            tx.animated();
        });
        for k in 0..10 {
            rt.frame(if k == 0 { 0.0 } else { 1.0 / 120.0 });
            assert_eq!(glyph_y(&rt, C_WORKING), Some(w0));
            assert_eq!(glyph_y(&rt, C_BELOW0), Some(b0));
            assert_eq!(glyph_y(&rt, C_BELOWL), Some(bl0));
            assert_sticky_exact_in(&rt.elements(), scale, "rev-expand-1");
        }
        rt.update(|m, tx| {
            m.diff_open = false;
            m.diff_closing = true;
            m.diff_ride_bottom = false;
            tx.animated();
        });
        for k in 0..10 {
            rt.frame(if k == 0 { 0.0 } else { 1.0 / 120.0 });
            assert_eq!(glyph_y(&rt, C_WORKING), Some(w0));
            assert_eq!(glyph_y(&rt, C_BELOW0), Some(b0));
            assert_eq!(glyph_y(&rt, C_BELOWL), Some(bl0));
            assert_sticky_exact_in(&rt.elements(), scale, "rev-collapse");
        }
        rt.update(|m, tx| {
            m.diff_open = true;
            m.diff_closing = false;
            tx.animated();
        });
        for k in 0..60 {
            rt.frame(if k == 0 { 0.0 } else { 1.0 / 120.0 });
            assert_eq!(glyph_y(&rt, C_WORKING), Some(w0));
            assert_eq!(glyph_y(&rt, C_BELOW0), Some(b0));
            assert_eq!(glyph_y(&rt, C_BELOWL), Some(bl0));
            assert_sticky_exact_in(&rt.elements(), scale, "rev-expand-2");
        }

        // Collapse outer tool group while the inner diff is open.
        rt.update(|m, tx| {
            m.group_open = false;
            m.group_closing = true;
            tx.animated();
        });
        let mut prev_gh = rect_of(&rt, "group-head").unwrap()[1];
        for k in 0..60 {
            rt.frame(if k == 0 { 0.0 } else { 1.0 / 120.0 });
            let ctx = format!("outer-close s={scale} sp={spatial} k={k}");
            assert_eq!(glyph_y(&rt, C_WORKING), Some(w0), "{ctx}: working drifted");
            let els = rt.elements();
            assert_sticky_exact_in(&els, scale, &ctx);
            let gh = find_rect(&els, "group-head").unwrap()[1];
            assert!(gh >= prev_gh - 1e-3, "{ctx}: group-head reversed {prev_gh} -> {gh}");
            prev_gh = gh;
            assert_eq!(rt.paint_keep_mismatches(), 0, "{ctx}: PaintKeep mismatch");
        }
    }
}

fn run_overflow_boundary_crossing(scale: f32) {
    // Collapsed total height: 20 + 160 + ~548 + 36 = ~764 pt < VP_H (900 pt).
    // Expanded total height: ~764 + 553 = ~1317 pt > VP_H (900 pt).
    for &spatial in &[true, false] {
        let mut rt = make_inverted_rt(scale, spatial, 20.0, 0.0);
        let els0 = rt.elements();
        let w_start = find_rect(&els0, "working").unwrap()[1];
        let b_start = find_rect(&els0, "below-0").unwrap()[1];
        let mut prev_dh = find_rect(&els0, "diff-head").unwrap()[1];
        assert!(w_start + 36.0 < VP_H - 10.0, "must start non-overflowing, got {w_start}");
        let gap0 = w_start - b_start;

        // Expand across H_k == V: `working - below-0` must stay exact on every frame (no
        // 1-frame nested-deficit lag), `working` never overflows past `VP_H - 36`, and
        // `diff-head` never moves downward.
        rt.update(|m, tx| {
            m.diff_open = true;
            m.diff_ride_bottom = true;
            tx.animated();
        });
        // `ElementInfo::rect` reflects the 1/64 device-pixel `grid_f64` drawn scroll offset,
        // so allow one 1/64 px quantum on the pinned-bottom rect bound while requiring exact
        // 0 px painted glyph invariance once `working` reaches the bottom edge.
        let q_pt = 1.0 / (64.0 * scale) + 1e-4;
        let mut prev_w = w_start;
        let mut pinned_w_glyph: Option<f32> = None;
        let mut pinned_b_glyph: Option<f32> = None;
        for k in 0..55 {
            rt.frame(if k == 0 { 0.0 } else { 1.0 / 120.0 });
            let ctx = format!("ov-exp s={scale} sp={spatial} k={k}");
            let els = rt.elements();
            let w = find_rect(&els, "working").unwrap()[1];
            let b = find_rect(&els, "below-0").unwrap()[1];
            let dh = find_rect(&els, "diff-head").unwrap()[1];
            assert!(((w - b) - gap0).abs() * scale <= 1e-3, "{ctx}: below-0/working gap drifted");
            assert!(w >= prev_w - q_pt && w <= VP_H - 36.0 + q_pt, "{ctx}: working={w} prev={prev_w}");
            assert!(dh <= prev_dh + q_pt, "{ctx}: diff-head reversed {prev_dh} -> {dh}");
            if (w - (VP_H - 36.0)).abs() <= q_pt {
                let wg = glyph_y(&rt, C_WORKING).unwrap();
                let bg = glyph_y(&rt, C_BELOW0).unwrap();
                assert_eq!(wg, *pinned_w_glyph.get_or_insert(wg), "{ctx}: pinned working glyph shifted");
                assert_eq!(bg, *pinned_b_glyph.get_or_insert(bg), "{ctx}: pinned below-0 glyph shifted");
            }
            assert_sticky_exact_in(&els, scale, &ctx);
            prev_w = w;
            prev_dh = dh;
        }
        assert!((prev_w - (VP_H - 36.0)).abs() <= q_pt, "must end pinned at bottom");

        // Collapse back across H_k == V.
        rt.update(|m, tx| {
            m.diff_open = false;
            m.diff_closing = true;
            m.diff_ride_bottom = false;
            tx.animated();
        });
        for k in 0..55 {
            rt.frame(if k == 0 { 0.0 } else { 1.0 / 120.0 });
            let ctx = format!("ov-col s={scale} sp={spatial} k={k}");
            let els = rt.elements();
            let w = find_rect(&els, "working").unwrap()[1];
            let b = find_rect(&els, "below-0").unwrap()[1];
            let dh = find_rect(&els, "diff-head").unwrap()[1];
            assert!(((w - b) - gap0).abs() * scale <= 1e-3, "{ctx}: below-0/working gap drifted");
            assert!(w <= prev_w + q_pt && w >= w_start - q_pt, "{ctx}: working={w} prev={prev_w}");
            assert!(dh >= prev_dh - q_pt, "{ctx}: diff-head reversed {prev_dh} -> {dh}");
            assert_sticky_exact_in(&els, scale, &ctx);
            prev_w = w;
            prev_dh = dh;
        }
        assert_eq!(rt.paint_keep_mismatches(), 0);
    }
}

// Split per scale so each test stays well below nextest's 60 s CI slow-timeout under opt-level 0.
macro_rules! per_scale_tests {
    ($mod_name:ident, $scale:expr) => {
        mod $mod_name {
            use super::*;
            #[test] fn spatial_on() { run_rates($scale, true); }
            #[test] fn spatial_off() { run_rates($scale, false); }
            #[test] fn handoff_phases() { run_handoff_phases($scale); }
            #[test] fn reversals_and_outer_collapse() { run_reversals_and_outer_collapse($scale); }
            #[test] fn overflow_boundary_crossing() { run_overflow_boundary_crossing($scale); }
        }
    };
}

per_scale_tests!(scale_100, 1.0);
per_scale_tests!(scale_125, 1.25);
per_scale_tests!(scale_150, 1.5);
per_scale_tests!(scale_175, 1.75);
per_scale_tests!(scale_200, 2.0);

#[test]
fn preexisting_ride_bottom_footer_stays_stationary_across_fractional_growth() {
    fn footer_view(open: &bool, _: &mut Cx<bool>) -> El {
        let mut body = col().key("row").w_full().fold_glide(FOLD);
        body = body.child(el().key("head").w_full().h(if *open { 32.0 + 553.0 } else { 32.0 }));
        body = body.child(
            row()
                .key("footer")
                .w_full()
                .h(28.0)
                .center_y()
                .ride_bottom(0.0)
                .child(text("F").color(C_WORKING)),
        );
        let stack = col()
            .key("stack")
            .w_full()
            .growth(growth_spec())
            .child(el().key("hist").w_full().h(1200.0))
            .child(body);
        col().key("vp").size(400.0, 600.0).scroll(ScrollSpec::stick_bottom()).child(stack)
    }

    for &scale in &SCALES {
        let mut rt = Runtime::new(false, footer_view, (400.0, 600.0), Env::new(true, scale));
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        let f0 = glyph_y(&rt, C_WORKING).expect("footer glyph");
        rt.update(|open, tx| { *open = true; tx.animated(); });
        for k in 0..60 {
            rt.frame(if k == 0 { 0.0 } else { 1.0 / 120.0 });
            assert_eq!(glyph_y(&rt, C_WORKING), Some(f0), "s={scale} k={k}: pre-existing ride_bottom footer shifted");
        }
        assert_eq!(rt.paint_keep_mismatches(), 0);
    }
}
