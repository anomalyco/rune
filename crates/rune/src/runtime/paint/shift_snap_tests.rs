//! Regression tests for whole-pixel scroll snapping under `outline_gliding == false` (low-tier
//! adapters) and live `own_paints` evaluation inside `soft_fade_isolate`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::text::outline::Support;
use crate::{
    Color, Cx, El, Env, FontSmoothing, Runtime, ScrollFade, ScrollSpec, Spring, TextStyle, col, el,
    text,
};

fn whole(v: f32) -> bool {
    v.fract() == 0.0
}

/// With `outline_gliding == false` (low-fill-rate integrated / mobile / software GPU), fractional
/// vertical scroll snaps rigid translations to whole physical pixels so `PaintKeep` (`shift::plan`)
/// reuses visible rows on every scroll step with zero mismatches, `TextQuads` stays on resting
/// phase 0 (`glide_len() == 0`), and Windfoil stays on `Emit::Atlas`.
#[test]
fn outline_gliding_off_snaps_scroll_for_paint_keep_while_keeping_non_scroll_glides_continuous() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24).map(|i| {
                el().key(format!("row-{i}"))
                    .size(220.0, 26.0)
                    .fill(Color {
                        r: 0.2,
                        g: 0.3,
                        b: 0.4,
                        a: if i == 3 { 0.85 } else { 0.2 },
                    })
                    .child(
                        text(format!("Row {i:02} whole-pixel scroll"))
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    )
            }))
    }

    let mut rt = Runtime::new((), scroll_view, (240.0, 200.0), Env::new(true, 1.5));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt.text.atlas.outlines.set_support(Support::Drawn);
    rt.set_outline_gliding(false);
    rt.frame(0.0);

    let row_y = |rt: &Runtime<()>| -> f32 {
        rt.instances
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.fill[3] - 0.85).abs() < 0.02)
            .expect("row-3 rect")
            .rect[1]
    };

    let mut prev_y = row_y(&rt);
    assert!(whole(prev_y), "resting row starts on whole pixel: {prev_y}");

    let mut kept_frames = 0usize;
    let mut moved_frames = 0usize;
    for step in 1..=14 {
        // Fractional delta: 1.7 pt @ 1.5x = 2.55 px/frame.
        rt.wheel(120.0, 100.0, -1.7);
        rt.frame(1.0 / 120.0);
        let y = row_y(&rt);
        let dy = y - prev_y;
        assert!(whole(y), "step={step}: snapped scroll y must stay integer: {y}");
        assert!(whole(dy), "step={step}: snapped scroll dy must stay integer: {dy}");
        if dy != 0.0 {
            moved_frames += 1;
            if rt.paint_keep_last_kept() > 0 {
                kept_frames += 1;
            }
        }
        let glyphs: Vec<_> = rt
            .instances
            .iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
            .collect();
        assert!(!glyphs.is_empty());
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "step={step}: outline_gliding=false scroll must stay on Emit::Atlas"
        );
        assert_eq!(
            rt.paint.text_quads.or_init().glide_len(),
            0,
            "step={step}: whole-pixel scroll must not allocate non-zero TextQuads glide phases"
        );
        assert_eq!(
            rt.paint_keep_mismatches(),
            0,
            "step={step}: PaintKeep mismatch under snapped scroll"
        );
        prev_y = y;
    }
    assert!(moved_frames >= 8, "expected multiple scroll steps, got {moved_frames}");
    assert!(
        kept_frames >= 6,
        "expected high PaintKeep reuse during snapped scroll, got {kept_frames}/{moved_frames}"
    );

    // Non-scroll `offset_motion` glides (e.g. sliding sidebar) stay untouched and still exercise
    // quantized `TextQuads` glide phases even when `outline_gliding == false`.
    fn sidebar_view(x: &f32, _: &mut Cx<f32>) -> El {
        el().size(320.0, 120.0).child(
            col()
                .key("sidebar-inner")
                .size(220.0, 100.0)
                .offset(*x, 0.0)
                .offset_motion(Spring::new(0.25, 0.0))
                .child(
                    text("Sliding sidebar label")
                        .font(TextStyle::new(13.0, 500.0))
                        .color(Color::WHITE)
                        .key("lbl"),
                ),
        )
    }

    let mut side = Runtime::new(-60.0f32, sidebar_view, (320.0, 120.0), Env::new(true, 1.5));
    side.set_system_reduced_motion(false);
    side.set_font_smoothing(FontSmoothing::WindfoilChromium);
    side.text.atlas.outlines.set_support(Support::Drawn);
    side.set_outline_gliding(false);
    side.frame(0.0);
    side.update(|x, _| *x = 20.0);

    let mut saw_glide_phase = false;
    for _ in 0..24 {
        side.paint.keep.or_insert().off_once = true;
        side.frame(1.0 / 120.0);
        if side.paint.text_quads.or_init().glide_len() > 0 {
            saw_glide_phase = true;
        }
        assert_eq!(side.paint_keep_mismatches(), 0);
    }
    assert!(
        saw_glide_phase,
        "non-scroll offset_motion glide must keep quantized TextQuads glide phases"
    );
}

/// Interactive rows inside a `ScrollFade` region that configure `hover_fill` / `hover_border`
/// without a resting fill must count only their live paints (`live_own_paints == 1` while
/// unhovered), avoiding false `soft_fade_isolate` `BeginLayer` passes until hover activates.
#[test]
fn soft_fade_isolate_uses_live_own_paints_for_unhovered_hover_fill_rows() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_fade(ScrollFade::strength(36.0))
            .children((0..12).map(|i| {
                text(format!("Interactive row {i:02}"))
                    .key(format!("row-{i}"))
                    .w(220.0)
                    .h(24.0)
                    .hover_fill(Color {
                        r: 0.3,
                        g: 0.4,
                        b: 0.6,
                        a: 0.5,
                    })
                    .hover_border(Color::WHITE)
                    .border(1.0, Color::TRANSPARENT)
                    .font(TextStyle::new(13.0, 500.0))
                    .color(Color::WHITE)
            }))
    }

    let mut rt = Runtime::new((), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    // Scroll down slightly so the top soft-fade band (`36 pt`) actively overlaps rows.
    rt.wheel(120.0, 80.0, -12.0);
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    let layer_count = |rt: &Runtime<()>| -> usize {
        rt.instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Layer))
            .count()
    };

    // Unhovered: rows in the soft-fade band paint only text (`live_own_paints == 1`), so zero
    // offscreen isolation layers are opened.
    assert_eq!(
        layer_count(&rt),
        0,
        "unhovered hover_fill + text rows inside ScrollFade must not open soft_fade_isolate layers"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Hover a row sitting inside the top 36 pt fade band: hover_fill activates (`live_own_paints >= 2`)
    // and opens a `soft_fade_isolate` layer for that row cleanly.
    rt.pointer_move(80.0, 14.0);
    rt.frame(1.0 / 60.0);
    assert!(
        layer_count(&rt) >= 1,
        "hovering a row inside ScrollFade must activate soft_fade_isolate once hover_fill paints"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Move pointer away and let hover fade settle back to 0: isolation drops back to 0 cleanly.
    rt.pointer_move(239.0, 159.0);
    rt.pointer_leave();
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert_eq!(
        layer_count(&rt),
        0,
        "settling hover back to 0 must drop soft_fade_isolate layers back to 0"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

/// Material-backed rows (which can synthesize a fallback fill even when `fill.a == 0`), icon + fill
/// rows, and outline + text rows inside `ScrollFade` must still isolate (`live_own_paints >= 2`).
#[test]
fn soft_fade_isolate_preserves_isolation_for_material_icon_and_outline_rows() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    static TEST_ICON: crate::text::Icon = crate::text::Icon {
        name: "test-fade-icon",
        view: 16.0,
        body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
    };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_fade(ScrollFade::strength(48.0))
            .child(
                text("Material row")
                    .key("mat-row")
                    .w(220.0)
                    .h(20.0)
                    .system_material(crate::SystemMaterial::Popover)
                    .font(TextStyle::new(13.0, 500.0))
                    .color(Color::WHITE),
            )
            .child(
                crate::el::icon(&TEST_ICON, 14.0)
                    .key("icon-row")
                    .size(220.0, 20.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: 0.8 }),
            )
            .child(
                text("Outlined row")
                    .key("outline-row")
                    .w(220.0)
                    .h(20.0)
                    .outline(1.0, 0.0, Color::WHITE)
                    .font(TextStyle::new(13.0, 500.0))
                    .color(Color::WHITE),
            )
            .children((0..10).map(|i| {
                el().key(format!("pad-{i}")).size(220.0, 24.0)
            }))
    }

    let mut rt = Runtime::new((), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    // Scroll slightly so the top soft-fade band (`48 pt`) actively covers all three rows.
    rt.wheel(120.0, 80.0, -4.0);
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    let layers = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Layer))
        .count();
    assert!(
        layers >= 3,
        "material + text, fill + icon, and outline + text rows inside ScrollFade must all keep soft_fade_isolate layers (got {layers})"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn recompute_shifted_hit_y_clamps_hidden_group_to_parent_group_rect() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    use crate::render::NO_CLIP;
    use crate::runtime::paint::inh::DEFAULT_GROUP_RECT;
    use super::{MovingInhPlan, ShiftMode, ShiftPlan};

    let make_plan = |outer_group_rect: [f32; 4]| ShiftPlan {
        mode: ShiftMode::Visible,
        ddx: 0.0,
        ddy: 0.0,
        ddy64: 0.0,
        ddx_px: 0.0,
        ddy_px: 0.0,
        shift_x: 0.0,
        shift_y: 0.0,
        old_dy: 0.0,
        new_dy: 0.0,
        old_rigid_y: 0.0,
        new_rigid_y: 0.0,
        old_scroll_dy_err: 0.0,
        new_scroll_dy_err: 0.0,
        old_scroll_rigid_err: 0.0,
        new_scroll_rigid_err: 0.0,
        has_scroll_err: false,
        recompute_drawn_y: true,
        old_outer_clip: NO_CLIP,
        old_outer_paint_clip: NO_CLIP,
        outer_clip: NO_CLIP,
        outer_paint_clip: NO_CLIP,
        clip_changed: false,
        outer_group_rect,
        group_rect_moved: false,
        outer_fade_origin: NO_CLIP,
        outer_paint_fade_origin: NO_CLIP,
        fade_origin_changed: false,
        inh_base: 0,
        inh_full: 0,
        flags: 0,
        contain: 0,
        contain_x_shifted: false,
        outer_snap_steady_x: 0.0,
        outer_snap_contain_x: 0.0,
        snap_layer: 0,
        edge_clipped: false,
        origin_rebase_y: 0.0,
        snap_shift_int_delta: 0,
        outer_growth_bottom: None,
        growth_bottom_changed: false,
        growth_bottom_base_xor: 0,
        eff_opacity_base_xor: 0,
        moving: MovingInhPlan::NONE,
    };

    fn direct_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(240.0, 200.0)
            .child(
                crate::row()
                    .key("grp")
                    .absolute(10.0, 20.0)
                    .size(120.0, 30.0)
                    .hover_group()
                    .hover_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
                    .child(
                        el().key("overflow-btn")
                            .absolute(10.0, -10.0)
                            .size(40.0, 60.0)
                            .group_opacity(0.0, 1.0)
                            .group_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
                            .on_press(|_: &mut ()| {}),
                    )
                    .child(
                        el().key("mid-btn")
                            .absolute(60.0, -10.0)
                            .size(40.0, 60.0)
                            .group_opacity(0.5, 1.0)
                            .group_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
                            .on_press(|_: &mut ()| {}),
                    ),
            )
            .child(
                el().key("unbounded-btn")
                    .absolute(150.0, 25.0)
                    .size(40.0, 30.0)
                    .group_opacity(0.0, 1.0)
                    .group_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
                    .on_press(|_: &mut ()| {}),
            )
    }

    let s = 1.5_f32;
    let mut rt = Runtime::new((), direct_view, (240.0, 200.0), Env::new(true, s));
    rt.frame(0.0);

    let slot_of = |rt: &Runtime<()>, key: &str| {
        rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap()
    };
    let grp_idx = slot_of(&rt, "grp");
    let overflow_idx = slot_of(&rt, "overflow-btn");
    let mid_idx = slot_of(&rt, "mid-btn");
    let unbounded_idx = slot_of(&rt, "unbounded-btn");
    let (overflow_id, mid_id, unbounded_id) = (
        rt.tree.node(overflow_idx).id,
        rt.tree.node(mid_idx).id,
        rt.tree.node(unbounded_idx).id,
    );
    let hit_y = |rt: &Runtime<()>, target| {
        let r = rt.hit.hits.iter().find(|&&(id, _)| id == target).expect("hit entry").1;
        [r[1], r[3]]
    };

    let orig_overflow = hit_y(&rt, overflow_id);
    let orig_unbounded = hit_y(&rt, unbounded_id);
    let exp_overflow = rune_runtime_paint::runtime::paint::keep::layout_shift::node_hit_xy_bounds(
        &rt.tree,
        rt.tree.geom(&rt.commit.layout),
        &rt.paint,
        &rt.scene,
        overflow_id,
        grp_idx,
        NO_CLIP,
        s,
        true,
    )
    .expect("node_hit_xy_bounds");
    assert_eq!(orig_overflow, [exp_overflow[1], exp_overflow[3]]);
    assert_eq!(orig_overflow, [20.0, 50.0]);
    assert_eq!(orig_unbounded, [25.0, 55.0]);

    for (id, rect) in &mut rt.hit.hits {
        if *id == overflow_id { (rect[1], rect[3]) = (-999.0, 999.0); }
        if *id == mid_id { (rect[1], rect[3]) = (-777.0, 777.0); }
        if *id == unbounded_id { (rect[1], rect[3]) = (-888.0, 888.0); }
    }
    for (id, rect) in &mut rt.hit.wheel_hits {
        if *id == overflow_id { (rect[1], rect[3]) = (-555.0, 555.0); }
    }

    let plan = make_plan(DEFAULT_GROUP_RECT);
    super::replay::recompute_shifted_hit_y(rt.core_mut(), 0, None, [0; 8], &plan, s, false);
    assert_eq!(hit_y(&rt, overflow_id), orig_overflow);
    assert_eq!(hit_y(&rt, unbounded_id), orig_unbounded);
    assert_eq!(hit_y(&rt, mid_id), [-777.0, 777.0], "group_hidden with opacity > 0.001 must fail closed");
    let wheel_overflow = rt.hit.wheel_hits.iter().find(|&&(id, _)| id == overflow_id).expect("wheel entry").1;
    assert_eq!([wheel_overflow[1], wheel_overflow[3]], [20.0, 50.0]);

    // Root-entry disjoint `outer_group_rect` clamps vertically to the same inverted edges as `intersect`.
    let disjoint_plan = make_plan([0.0, 100.3, 200.0, 120.3]);
    super::replay::recompute_shifted_hit_y(rt.core_mut(), overflow_idx, Some(grp_idx), [0; 8], &disjoint_plan, s, false);
    assert_eq!(hit_y(&rt, overflow_id), [(100.3_f32 * s) / s, (70.0_f32 * s) / s]);

    // End-to-end fractional scroll of hover_group rows with hidden buttons matches fresh paint.
    fn scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col().key("vp")
            .size(240.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24).map(|i| {
                crate::row()
                    .key(format!("row-{i}"))
                    .size(220.0, 28.0)
                    .hover_group()
                    .hover_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
                    .fill(Color { r: 0.16, g: 0.18, b: 0.22, a: 1.0 })
                    .child(
                        el().key(format!("act-{i}"))
                            .absolute(180.0, -4.0)
                            .size(28.0, 36.0)
                            .fill(Color::WHITE)
                            .group_opacity(0.0, 1.0)
                            .group_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
                            .on_press(|_: &mut ()| {}),
                    )
            }))
    }

    let mut strict = Runtime::new((), scroll_view, (240.0, 200.0), Env::new(true, s));
    let mut copy = Runtime::new((), scroll_view, (240.0, 200.0), Env::new(true, s));
    let mut fresh = Runtime::new((), scroll_view, (240.0, 200.0), Env::new(true, s));
    strict.set_paint_keep_strict(true);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.set_system_reduced_motion(false);
        r.frame(0.0);
    }
    copy.paint.keep.or_insert().force_copy = true;
    for step in 0..8 {
        for r in [&mut strict, &mut copy, &mut fresh] {
            // Wheel in the right gutter outside the 220 pt hover_group rows so rows stay unhovered.
            r.wheel(230.0, 100.0, -1.7);
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);
        assert_eq!(strict.paint_keep_mismatches(), 0, "step={step}: strict mismatch");
        super::tests::assert_matches_fresh(&mut copy, &mut fresh, &format!("hidden-scroll step={step}"));
    }
}

#[test]
fn hidden_filled_parent_preserves_centered_child_snap_and_rounded_mask_at_1_5x() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct State { hidden: bool, clicks: usize }
    fn center_view(s: &State, _: &mut Cx<State>) -> El {
        // 80 pt filled parent at 1.5x = [0, 120] px; centered 62 pt clipped child at x = 9 pt
        // spans [13.5, 106.5] px -> [14, 106] px with `next_snap_parent` vs [14, 107] px without.
        let mut parent = crate::row()
            .key("parent")
            .absolute(0.0, 0.0)
            .size(80.0, 40.0)
            .fill(Color::WHITE)
            .child(
                el().key("child")
                    .absolute(9.0, 0.0)
                    .size(62.0, 40.0)
                    .clip_soft(0.0)
                    .child(
                        el().key("grandchild")
                            .absolute(-10.0, 0.0)
                            .size(100.0, 40.0)
                            .on_press(|st: &mut State| st.clicks += 1),
                    ),
            );
        if s.hidden {
            parent = parent.group_opacity(0.0, 1.0).group_motion(crate::Anim::INSTANT, crate::Anim::INSTANT);
        }
        col().size(200.0, 100.0)
            .hover_group()
            .hover_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
            .child(parent)
    }

    let s = 1.5_f32;
    let mut hid = Runtime::new(State { hidden: true, clicks: 0 }, center_view, (200.0, 100.0), Env::new(true, s));
    let mut vis = Runtime::new(State { hidden: false, clicks: 0 }, center_view, (200.0, 100.0), Env::new(true, s));
    hid.frame(0.0);
    vis.frame(0.0);

    let slot = |rt: &Runtime<State>, key: &str| rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap();
    let (hp, hc, hg) = (slot(&hid, "parent"), slot(&hid, "child"), slot(&hid, "grandchild"));
    let (vc, vg) = (slot(&vis, "child"), slot(&vis, "grandchild"));
    assert!(hid.paint.inh_cold_of(&hid.paint.inh_scratch[hp]).snap_parent.is_some());
    let h_clip = hid.paint.inh_clip_of(&hid.paint.inh_scratch[hc]);
    let v_clip = vis.paint.inh_clip_of(&vis.paint.inh_scratch[vc]);
    assert_eq!([h_clip[0], h_clip[2]], [14.0, 106.0], "centered 62 pt child must snap to [14, 106] px");
    assert_eq!(h_clip.map(f32::to_bits), v_clip.map(f32::to_bits));

    let (hg_id, vg_id) = (hid.tree.node(hg).id, vis.tree.node(vg).id);
    let h_hit = hid.hit.hits.iter().find(|&&(id, _)| id == hg_id).expect("hidden grandchild hit").1;
    let v_hit = vis.hit.hits.iter().find(|&&(id, _)| id == vg_id).expect("visible grandchild hit").1;
    assert_eq!(h_hit.map(f32::to_bits), v_hit.map(f32::to_bits));

    // Hidden node with own rounded clip preserves inherited `rounded` mask and matches fresh on scroll.
    fn round_scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col().key("vp")
            .size(240.0, 180.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..16).map(|i| {
                crate::row()
                    .key(format!("row-{i}"))
                    .size(220.0, 28.0)
                    .hover_group()
                    .hover_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
                    .child(
                        crate::row()
                            .key(format!("hid-round-{i}"))
                            .absolute(100.0, 2.0)
                            .size(80.0, 24.0)
                            .group_opacity(0.0, 1.0)
                            .group_motion(crate::Anim::INSTANT, crate::Anim::INSTANT)
                            .clip_rounded(6.0)
                            .child(el().size(100.0, 24.0).on_press(|_: &mut ()| {})),
                    )
            }))
    }

    let mut strict = Runtime::new((), round_scroll_view, (240.0, 180.0), Env::new(true, s));
    let mut copy = Runtime::new((), round_scroll_view, (240.0, 180.0), Env::new(true, s));
    let mut fresh = Runtime::new((), round_scroll_view, (240.0, 180.0), Env::new(true, s));
    strict.set_paint_keep_strict(true);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.set_system_reduced_motion(false);
        r.frame(0.0);
    }
    copy.paint.keep.or_insert().force_copy = true;
    for step in 0..5 {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.wheel(230.0, 90.0, -2.0);
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);
        assert_eq!(strict.paint_keep_mismatches(), 0, "step={step}: strict mismatch");
        super::tests::assert_matches_fresh(&mut copy, &mut fresh, &format!("hid-round-scroll step={step}"));
        let ci = copy.tree.find_slot(|n| n.key.as_deref() == Some("hid-round-2")).unwrap();
        let fi = fresh.tree.find_slot(|n| n.key.as_deref() == Some("hid-round-2")).unwrap();
        let cr = copy.paint.inh_cold_of(&copy.paint.inh_scratch[ci]).rounded;
        let fr = fresh.paint.inh_cold_of(&fresh.paint.inh_scratch[fi]).rounded;
        assert!(cr.is_some(), "step={step}: hidden own clip_rounded must retain inherited rounded mask");
        assert_eq!(cr, fr, "step={step}: rounded mask diverged from fresh paint");
    }
}
