use crate::el::{GrowthSpec, ScrollSpec};
use crate::render::{KIND_GLYPH, KIND_RECT};
use crate::{
    Color, Cx, El, Env, FontSmoothing, GesturePhase, RendererKind, Runtime, Spring, TextStyle,
    WheelCurve, WheelEvent, col, el, text,
};

fn whole(v: f32) -> bool {
    v.fract() == 0.0
}

fn fill_y_by_alpha<S: 'static>(rt: &Runtime<S>, alpha: f32) -> f32 {
    rt.instances
        .iter()
        .find(|i| i.params[1] == KIND_RECT && (i.fill[3] - alpha).abs() < 0.02)
        .unwrap_or_else(|| panic!("missing KIND_RECT with alpha ~ {alpha}"))
        .rect[1]
}

fn el_y<S: 'static>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect[1]
}

#[test]
fn continuous_subpixel_scroll_glides_every_frame_and_lands_snapped() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24).map(|i| {
                let alpha = if i == 2 { 0.85 } else if i == 3 { 0.65 } else { 0.35 };
                el().key(format!("r{i}"))
                    .size(180.0, 24.0)
                    .fill(Color::WHITE.alpha(alpha))
            }))
    }

    let scale = 1.5f32;
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, scale));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    let y0 = fill_y_by_alpha(&rt, 0.85);
    let pitch0 = fill_y_by_alpha(&rt, 0.65) - y0;
    assert!(whole(y0), "resting frame starts snapped: {y0}");

    let mut ys = vec![y0];
    for step in 1..=12 {
        // 0.22 pt/frame @ 1.5x == 0.33 px/frame: would freeze ~67% of frames under hard int snap.
        rt.wheel(100.0, 100.0, -0.22);
        rt.frame(1.0 / 160.0);
        let y = fill_y_by_alpha(&rt, 0.85);
        let pitch = fill_y_by_alpha(&rt, 0.65) - y;
        assert!(
            (pitch - pitch0).abs() < 1e-4,
            "step={step}: inter-row spacing drifted ({pitch} vs {pitch0})"
        );
        ys.push(y);
    }

    let deltas: Vec<f32> = ys.windows(2).map(|w| (w[0] - w[1]).abs()).collect();
    let frozen = deltas.iter().filter(|&&d| d < 0.05).count();
    assert_eq!(frozen, 0, "zero frozen-by-int-snap frames allowed at 0.33 px/frame: deltas={deltas:?}");
    assert!(
        deltas.iter().all(|&d| d > 0.15 && d < 0.65),
        "each moving frame must advance continuously ~0.33 px without integer 1 px jumps: {deltas:?}"
    );
    assert!(ys[1..].iter().any(|&y| !whole(y)), "moving frames must take fractional positions: {ys:?}");

    // Stop scrolling and let `RigidGlide` ease smoothly back onto the integer pixel grid.
    let mut settle_ys = vec![*ys.last().unwrap()];
    for _ in 0..40 {
        let moving = rt.frame(1.0 / 120.0);
        settle_ys.push(fill_y_by_alpha(&rt, 0.85));
        if !moving {
            break;
        }
    }
    assert!(!rt.frame(1.0 / 120.0), "rigid glide must settle idle after RIGID_SETTLE");
    let landed = fill_y_by_alpha(&rt, 0.85);
    assert!(whole(landed), "resting frame must land exact-integer-snapped: {landed}");
    let max_settle_step = settle_ys.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(max_settle_step < 0.25, "settle ease must not pop: {settle_ys:?}");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn growth_track_climb_glides_continuously_with_zero_interline_desync_against_offset_sibling() {
    struct State {
        grow_h: f32,
        sib_off: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut stack = col().key("stack").w_full().growth(GrowthSpec::default());
        for i in 0..12 {
            let row_el = if i == 7 {
                el().key("above")
                    .w_full()
                    .h(24.0)
                    .fill(Color::WHITE.alpha(0.75))
                    .child(text("Above row").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE))
            } else if i == 8 {
                el().key("growing")
                    .w_full()
                    .h(s.grow_h)
                    .fill(Color::WHITE.alpha(0.35))
            } else if i == 9 {
                el().key("below")
                    .w_full()
                    .h(24.0)
                    .fill(Color::WHITE.alpha(0.85))
                    .child(
                        el().key("offset-sib")
                            .size(60.0, 16.0)
                            .offset(0.0, s.sib_off)
                            .offset_motion(Spring::new(0.25, 0.0))
                            .fill(Color::WHITE.alpha(0.95)),
                    )
            } else {
                el().key(format!("pad-{i}")).w_full().h(24.0)
            };
            stack = stack.child(row_el);
        }
        col().size(240.0, 200.0).child(
            col().key("scroll")
                .size(240.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(stack),
        )
    }

    let scale = 1.5f32;
    let mut rt = Runtime::new(State { grow_h: 24.0, sib_off: 0.0 }, view, (240.0, 200.0), Env::new(true, scale));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    let above0 = fill_y_by_alpha(&rt, 0.75);
    let below0 = fill_y_by_alpha(&rt, 0.85);
    let sib0 = fill_y_by_alpha(&rt, 0.95);
    let sep_bias = (below0 - above0) - (el_y(&rt, "below") - el_y(&rt, "above")) * scale;
    let sib_bias = (sib0 - above0) - (el_y(&rt, "offset-sib") - el_y(&rt, "above")) * scale;

    // Trigger both GrowTrack climb and a simultaneous El::offset spring on a sibling (12 pt = 18 exact px @ 1.5x).
    rt.update(|s, _| {
        s.grow_h = 84.0;
        s.sib_off = 12.0;
    });

    let mut max_row_desync = 0.0f32;
    let mut max_sib_desync = 0.0f32;
    let mut any_fractional_above = false;
    let mut prev_a = above0;
    let mut prev_ea = el_y(&rt, "above") * scale;
    let mut moving_steps = 0usize;
    let mut frozen_while_moving = 0usize;

    for _ in 0..32 {
        rt.frame(1.0 / 160.0);
        let a = fill_y_by_alpha(&rt, 0.75);
        let b = fill_y_by_alpha(&rt, 0.85);
        let sib = fill_y_by_alpha(&rt, 0.95);
        let ea = el_y(&rt, "above") * scale;
        let eb = el_y(&rt, "below") * scale;
        let es = el_y(&rt, "offset-sib") * scale;

        any_fractional_above |= !whole(a);
        let exact_step = (ea - prev_ea).abs();
        let drawn_step = (a - prev_a).abs();
        if exact_step > 0.12 {
            moving_steps += 1;
            if drawn_step < 0.02 {
                frozen_while_moving += 1;
            }
        }
        prev_a = a;
        prev_ea = ea;

        max_row_desync = max_row_desync.max(((b - a) - (eb - ea) - sep_bias).abs());
        max_sib_desync = max_sib_desync.max(((sib - a) - (es - ea) - sib_bias).abs());
    }

    assert!(moving_steps >= 8, "expected GrowTrack climb frames, got {moving_steps}");
    assert_eq!(frozen_while_moving, 0, "GrowTrack climb must not stall on integer snap boundaries");
    assert!(any_fractional_above, "GrowTrack climb must glide continuously sub-pixel");
    assert!(
        max_row_desync < 0.05,
        "rows above/below growing row desynced by {max_row_desync:.4} px (expected < 0.05 px)"
    );
    assert!(
        max_sib_desync < 0.05,
        "El::offset sibling desynced against GrowTrack row by {max_sib_desync:.4} px (expected < 0.05 px)"
    );

    // Let growth, offset spring, and rigid settle finish completely.
    for _ in 0..240 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    assert!(whole(fill_y_by_alpha(&rt, 0.75)), "above row lands snapped at rest");
    assert!(whole(fill_y_by_alpha(&rt, 0.85)), "below row lands snapped at rest");
    assert!(whole(fill_y_by_alpha(&rt, 0.95)), "offset sibling lands snapped at rest");
}

#[test]
fn windfoil_text_emits_unquantized_outline_pen_during_translation_and_lands_on_atlas() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(220.0, 180.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..20).map(|i| {
                let mut r = el().key(format!("r{i}")).size(200.0, 24.0);
                if i == 2 {
                    r = r
                        .fill(Color::WHITE.alpha(0.8))
                        .child(text("Smooth glide").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE));
                }
                r
            }))
    }

    let scale = 1.5f32;
    let mut rt = Runtime::new((), view, (220.0, 180.0), Env::new(true, scale));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(FontSmoothing::Windfoil);
    rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    rt.frame(0.0);

    let rest_glyphs: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
    assert!(!rest_glyphs.is_empty(), "text emits glyphs at rest");
    assert!(
        rest_glyphs.iter().all(|g| g.radii[3] == 0.0),
        "resting Windfoil text must emit Emit::Atlas"
    );

    let mut saw_unquantized_outline = false;
    let mut prev_box_y = fill_y_by_alpha(&rt, 0.8);
    let mut prev_pen_y: Option<f32> = None;
    for step in 1..=9 {
        // 0.22 pt @ 1.5x = 0.33 px -> NOT a multiple of 0.25 px (`GLIDE_PHASES = 4`).
        rt.wheel(100.0, 90.0, -0.22);
        rt.frame(1.0 / 160.0);
        let box_y = fill_y_by_alpha(&rt, 0.8);
        let glyphs: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
        assert!(!glyphs.is_empty());
        if (box_y - box_y.round()).abs() >= 1.0 / 256.0 {
            assert!(
                glyphs.iter().all(|g| g.radii[3] == 1.0),
                "step={step}: translating Windfoil text must emit Emit::Outline (radii[3] == 1.0)"
            );
            let pen_y = glyphs[0].radii[1];
            let q4 = (pen_y * 4.0 - (pen_y * 4.0).round()).abs();
            if q4 > 0.05 {
                saw_unquantized_outline = true;
            }
            if let Some(prev_p) = prev_pen_y {
                assert!(
                    ((pen_y - prev_p) - (box_y - prev_box_y)).abs() < 1e-3,
                    "step={step}: Windfoil outline pen.y delta ({}) must lock to box delta ({})",
                    pen_y - prev_p,
                    box_y - prev_box_y
                );
            }
            prev_pen_y = Some(pen_y);
        }
        prev_box_y = box_y;
    }
    assert!(
        saw_unquantized_outline,
        "Windfoil outline pen.y must stay unquantized (not snapped to 0.25 px GLIDE_PHASES)"
    );

    // Let RigidGlide + RasterPath::Landing settle back to Still.
    for _ in 0..45 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    let settled_glyphs: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
    assert!(!settled_glyphs.is_empty());
    assert!(
        settled_glyphs.iter().all(|g| g.radii[3] == 0.0),
        "settled Windfoil text must switch cleanly back to Emit::Atlas"
    );
    assert!(whole(fill_y_by_alpha(&rt, 0.8)), "box lands on whole pixel at rest");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn classic_font_smoothing_stays_on_atlas_during_rigid_glide() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(220.0, 180.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..16).map(|i| {
                let mut r = el().key(format!("r{i}")).size(200.0, 24.0);
                if i == 2 {
                    r = r
                        .fill(Color::WHITE.alpha(0.8))
                        .child(text("Classic atlas").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE));
                }
                r
            }))
    }

    let mut rt = Runtime::new((), view, (220.0, 180.0), Env::new(true, 1.5));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(FontSmoothing::On);
    rt.frame(0.0);
    let glyph_count = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).count();
    let masks0 = rt.text.atlas.glyph_entries();

    for step in 1..=10 {
        rt.wheel(100.0, 90.0, -0.22);
        rt.frame(1.0 / 160.0);
        let glyphs: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
        assert!(!glyphs.is_empty());
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "step={step}: Classic font smoothing must stay on Emit::Atlas"
        );
    }
    let added = rt.text.atlas.glyph_entries() - masks0;
    assert!(
        added <= glyph_count * crate::text::GLIDE_PHASES as usize,
        "Classic atlas masks must stay bounded: {added} added for {glyph_count} glyphs"
    );
    for _ in 0..45 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    assert!(whole(fill_y_by_alpha(&rt, 0.8)), "Classic scroll lands exact integer at rest");
}

#[test]
fn wheel_scroll_stays_continuous_mid_curve_and_lands_snapped() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..40).map(|i| {
                let alpha = if i == 2 { 0.85 } else { 0.3 };
                el().key(format!("r{i}")).size(180.0, 24.0).fill(Color::WHITE.alpha(alpha))
            }))
    }

    let scale = 1.5f32;
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, scale));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(true);
    rt.set_wheel_curve(WheelCurve::FastStart);
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(100.0, 100.0).notch(true));

    let scroll_idx = rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let scroll_id = rt.tree.nodes[scroll_idx].id;
    let mut frac_offset_frames = 0usize;
    let mut frac_paint_frames = 0usize;

    for _ in 0..160 {
        let moving = rt.frame(1.0 / 160.0);
        let off_px = rt.scroll.scrolls[&scroll_id].offset * f64::from(scale);
        let y = fill_y_by_alpha(&rt, 0.85);
        if rt.scroll.scrolls[&scroll_id].mode.wheel().is_some() {
            if (off_px - off_px.round()).abs() > 0.02 {
                frac_offset_frames += 1;
            }
            if !whole(y) {
                frac_paint_frames += 1;
            }
        }
        if !moving {
            break;
        }
    }

    assert!(
        frac_offset_frames >= 5,
        "ScrollMode::Wheel must keep continuous fractional st.offset mid-curve, got {frac_offset_frames} frames"
    );
    assert!(
        frac_paint_frames >= 5,
        "ScrollMode::Wheel must paint continuous fractional rects mid-curve, got {frac_paint_frames} frames"
    );
    let final_off_px = rt.scroll.scrolls[&scroll_id].offset * f64::from(scale);
    assert!(
        (final_off_px - final_off_px.round()).abs() < 1e-4,
        "wheel scroll must land on exact device pixel grid: {final_off_px}"
    );
    assert!(whole(fill_y_by_alpha(&rt, 0.85)), "painted row must land on exact integer pixel at rest");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn rigid_glide_unit_release_and_settle_timing() {
    let id = rune_motion::NodeId(99);
    let mut g = super::Glides::default();
    // Initial frame at fractional offset 10.35 -> rests snapped (corr = -0.35, inactive).
    g.begin_frame(0.0, [800.0, 600.0]);
    let (c0, gl0) = g.rigid_glide(id, [0.0, 10.35], [false, false], [false, false], true);
    assert_eq!(gl0, [false, false]);
    assert_eq!(c0, [0.0, 0.0]);

    // Move by 0.40 px: releases 40% of resting correction (-0.35 -> -0.21), smooth C0 start.
    g.begin_frame(1.0 / 120.0, [800.0, 600.0]);
    let (c1, gl1) = g.rigid_glide(id, [0.0, 10.75], [false, true], [false, false], true);
    assert_eq!(gl1, [false, true]);
    assert!((c1[1] - (-0.35 * 0.6)).abs() < 1e-3, "smooth release over first 1 px: {c1:?}");

    // Move another 0.80 px (cumulative travel >= 1.0 px): corr reaches 0.0 -> pure continuous f32.
    g.begin_frame(2.0 / 120.0, [800.0, 600.0]);
    let (c2, gl2) = g.rigid_glide(id, [0.0, 11.55], [false, true], [false, false], true);
    assert_eq!(gl2, [false, true]);
    assert_eq!(c2[1], 0.0, "fully released after >= 1 px travel");

    // Motion stops at 11.55 (round = 12.0, rest_corr = +0.45): enters Settling and eases smoothly.
    g.begin_frame(3.0 / 120.0, [800.0, 600.0]);
    let (c3, gl3) = g.rigid_glide(id, [0.0, 11.55], [false, false], [false, false], true);
    assert_eq!(gl3, [false, true]);
    assert!(g.easing(), "settling keeps runtime clock awake");
    assert_eq!(c3[1], 0.0);

    // Mid-settle (~50% of RIGID_SETTLE): smoothstep is halfway toward +0.45.
    g.begin_frame(3.0 / 120.0 + super::RIGID_SETTLE * 0.5, [800.0, 600.0]);
    let (cmid, glmid) = g.rigid_glide(id, [0.0, 11.55], [false, false], [false, false], true);
    assert_eq!(glmid, [false, true]);
    assert!((cmid[1] - 0.225).abs() < 0.02, "mid-settle smoothstep: {cmid:?}");

    // Past RIGID_SETTLE: lands cleanly at Rest with easing == false.
    g.begin_frame(3.0 / 120.0 + super::RIGID_SETTLE + 0.01, [800.0, 600.0]);
    let (_, gl_end) = g.rigid_glide(id, [0.0, 11.55], [false, false], [false, false], true);
    assert_eq!(gl_end, [false, false]);
    assert!(!g.easing());
}

#[test]
fn rigid_glide_new_moving_track_releases_from_snapped_grid_and_settle_eases() {
    let id = rune_motion::NodeId(101);
    let mut g = super::Glides::default();
    // Pre-motion settled rest frame at 10.49 px paints at round(10.49) = 10.0 px and MUST record
    // prev_rigid even while settled so crossing 10.5 px on frame 1 never jumps 10 -> 11 px.
    g.begin_frame(0.0, [800.0, 600.0]);
    g.set_settled(true);
    let (c_rest, gl_rest) = g.rigid_glide(id, [0.0, 10.49], [false, false], [false, false], true);
    assert_eq!(gl_rest, [false, false]);
    let shift0 = super::rigid_shift_px([0.0, 10.49], c_rest, gl_rest)[1];
    assert_eq!(shift0, 10.0);

    // Frame 1 starts moving and crosses the half-pixel boundary (10.49 -> 10.51 px): zero jump!
    g.begin_frame(1.0 / 120.0, [800.0, 600.0]);
    let (c0, gl0) = g.rigid_glide(id, [0.0, 10.51], [false, true], [false, false], true);
    assert_eq!(gl0, [false, true]);
    let shift1 = super::rigid_shift_px([0.0, 10.51], c0, gl0)[1];
    assert!(
        (shift1 - shift0).abs() < 0.1,
        "crossing 10.49 -> 10.51 px from rest must not jump 1 px: shift0={shift0}, shift1={shift1}"
    );

    // Releases smoothly over the first 1 px of travel, then reaches pure continuous f32 (corr = 0).
    g.begin_frame(2.0 / 120.0, [800.0, 600.0]);
    let (c1, gl1) = g.rigid_glide(id, [0.0, 10.91], [false, true], [false, false], true);
    assert_eq!(gl1, [false, true]);
    assert!((c1[1] - (-0.49 * 0.58)).abs() < 1e-3, "smooth release over first 1 px: {c1:?}");

    g.begin_frame(3.0 / 120.0, [800.0, 600.0]);
    let (c2, gl2) = g.rigid_glide(id, [0.0, 11.55], [false, true], [false, false], true);
    assert_eq!(gl2, [false, true]);
    assert_eq!(c2[1], 0.0, "fully released after >= 1 px travel");

    // settle_rigid eases the residual instead of deleting the track.
    g.settle_rigid(id);
    assert!(g.easing(), "settle_rigid must ease fractional residual");

    g.begin_frame(3.0 / 120.0 + super::RIGID_SETTLE * 0.5, [800.0, 600.0]);
    let (cmid, glmid) = g.rigid_glide(id, [0.0, 11.55], [false, false], [false, false], true);
    assert_eq!(glmid, [false, true]);
    assert!((cmid[1] - 0.225).abs() < 0.02, "mid-settle smoothstep after settle_rigid: {cmid:?}");

    g.begin_frame(3.0 / 120.0 + super::RIGID_SETTLE + 0.01, [800.0, 600.0]);
    let (_, gl_end) = g.rigid_glide(id, [0.0, 11.55], [false, false], [false, false], true);
    assert_eq!(gl_end, [false, false]);
    assert!(!g.easing());

    // After snap_rigid at 10.49 px, immediate motion crossing 10.51 px seeds
    // from_corr = round(10.49) - 10.51 = -0.51 (zero jump!), whereas an instant jump to 500.49 px
    // with moving_hint == false stays at Rest with zero easing.
    let id2 = rune_motion::NodeId(102);
    g.begin_frame(1.0, [800.0, 600.0]);
    let _ = g.rigid_glide(id2, [0.0, 10.49], [false, false], [false, false], true);
    g.snap_rigid(id2);
    g.begin_frame(1.0 + 1.0 / 120.0, [800.0, 600.0]);
    let (cs, gls) = g.rigid_glide(id2, [0.0, 10.51], [false, true], [false, false], true);
    assert_eq!(gls, [false, true]);
    let shift_snap = super::rigid_shift_px([0.0, 10.51], cs, gls)[1];
    assert!(
        (shift_snap - 10.0).abs() < 0.1,
        "motion after snap_rigid across 10.49 -> 10.51 px must stay at 10.0 px: {shift_snap}"
    );
    g.snap_rigid(id2);
    g.begin_frame(1.0 + 2.0 / 120.0, [800.0, 600.0]);
    let (_, gl_jump) = g.rigid_glide(id2, [0.0, 500.49], [false, false], [false, false], true);
    assert_eq!(gl_jump, [false, false]);
    assert!(!g.easing());
}

#[test]
fn windfoil_stays_on_outline_across_integer_pixel_crossing_mid_glide() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(220.0, 180.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..20).map(|i| {
                let mut r = el().key(format!("r{i}")).size(200.0, 24.0);
                if i == 2 {
                    r = r
                        .fill(Color::WHITE.alpha(0.8))
                        .child(text("Integer cross").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE));
                }
                r
            }))
    }

    let mut rt = Runtime::new((), view, (220.0, 180.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(FontSmoothing::Windfoil);
    rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    rt.frame(0.0);

    let mut saw_integer_crossing = false;
    for step in 1..=6 {
        // 0.5 px/frame at 1x crosses exact integer pixels on steps 2, 4, 6.
        rt.wheel(100.0, 90.0, -0.5);
        rt.frame(1.0 / 120.0);
        let box_y = fill_y_by_alpha(&rt, 0.8);
        let glyphs: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
        assert!(!glyphs.is_empty());
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 1.0),
            "step={step} (box_y={box_y}): Windfoil must stay on Emit::Outline across integer crossings mid-glide"
        );
        if whole(box_y) {
            saw_integer_crossing = true;
        }
    }
    assert!(saw_integer_crossing, "expected exact integer crossing mid-glide");

    for _ in 0..45 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    let settled: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
    assert!(!settled.is_empty());
    assert!(
        settled.iter().all(|g| g.radii[3] == 0.0),
        "settled Windfoil text must return to Emit::Atlas"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn interrupting_in_bounds_coast_eases_subpixel_residual_without_snapping() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..80).map(|i| {
                let alpha = if i == 8 { 0.85 } else { 0.3 };
                el().key(format!("r{i}")).size(180.0, 24.0).fill(Color::WHITE.alpha(alpha))
            }))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.set_trackpad_momentum(true);
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true));
    rt.frame(1.0 / 60.0);
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(100.0, 100.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(1.0 / 60.0);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt.frame(1.0 / 60.0), "coast active");

    let y0 = fill_y_by_alpha(&rt, 0.85);
    let residual = (y0 - y0.round()).abs();
    assert!(residual > 0.05, "expected fractional coast position, got {y0}");

    rt.pointer_down(100.0, 100.0);
    rt.pointer_up(100.0, 100.0);
    let mut ys = vec![y0];
    for _ in 0..30 {
        let moving = rt.frame(1.0 / 120.0);
        ys.push(fill_y_by_alpha(&rt, 0.85));
        if !moving {
            break;
        }
    }
    assert!(
        (ys[1] - ys[0]).abs() < residual * 0.5,
        "interrupting in-bounds coast must ease residual rather than snap on frame 1: {ys:?}"
    );
    assert!(whole(*ys.last().unwrap()), "lands crisp on whole pixel after settle: {ys:?}");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn retained_fallback_atlas_and_easing_reject_rounded_slice_replay() {
    use crate::present::{LayerTraits, RetainedLayerId, RetainedLayerSpec};

    struct State {
        ty: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(77))
            .with_translation(rune_motion::Vec2::new(0.0, s.ty))
            .with_traits(LayerTraits::SUPPORTED_2D.with_composing_ime());
        el().w_full().h_full().child(
            el().key("pane")
                .absolute(10.0, 20.0)
                .size(160.0, 40.0)
                .fill(Color::WHITE.alpha(0.8))
                .child(text("Fallback").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE))
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(State { ty: 0.49 }, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(FontSmoothing::Windfoil);
    rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    rt.frame(0.0);

    let y0 = fill_y_by_alpha(&rt, 0.8);
    assert!(whole(y0), "resting fallback frame must land crisp on whole pixel: {y0}");
    let g0: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
    assert!(!g0.is_empty());
    assert!(g0.iter().all(|g| g.radii[3] == 0.0), "resting fallback text uses Emit::Atlas");

    // Cross the half-pixel boundary (0.49 -> 0.51 px): fallback must reject rounded slice replay
    // (which would step 1.0 px from 20 -> 21) and paint fresh with true RigidGlide-eased coords.
    rt.state.ty = 0.51;
    rt.invalidate();
    let moving = rt.frame(1.0 / 120.0);
    let y1 = fill_y_by_alpha(&rt, 0.8);
    assert!(
        (y1 - y0).abs() < 0.1,
        "retained fallback 0.49 -> 0.51 px must ease smoothly without a 1 px step: y0={y0}, y1={y1}"
    );
    assert!(moving, "easing fallback must keep runtime clock awake until settled");
    let g1: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
    assert!(!g1.is_empty());
    assert!(
        g1.iter().all(|g| g.radii[3] == 1.0),
        "fresh-painted Windfoil fallback must switch to Emit::Outline while easing"
    );

    let mut ys = vec![y1];
    for _ in 0..45 {
        let keep_going = rt.frame(1.0 / 120.0);
        ys.push(fill_y_by_alpha(&rt, 0.8));
        if !keep_going {
            break;
        }
    }
    assert!(
        whole(*ys.last().unwrap()),
        "retained fallback must land crisp on exact whole pixel at rest: {ys:?}"
    );
    let g_end: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
    assert!(!g_end.is_empty());
    assert!(
        g_end.iter().all(|g| g.radii[3] == 0.0),
        "settled fallback Windfoil text must return to Emit::Atlas"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn cpu_windfoil_scroll_keeps_cached_atlas_glyphs_and_fast_scroll_shift() {
    use crate::render::cpu_boot::{CpuPainter, Scene, Target, attach_text};
    use crate::text::outline::Support;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(220.0, 180.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..20).map(|i| {
                el().key(format!("r{i}"))
                    .size(200.0, 24.0)
                    .fill(Color::WHITE.alpha(if i == 2 { 0.8 } else { 0.15 }))
                    .child(text("Smooth CPU glide").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE))
            }))
    }

    for mode in [FontSmoothing::Windfoil, FontSmoothing::WindfoilChromium] {
        let (w, h) = (220u32, 180u32);
        let mut rt = Runtime::new((), view, (w as f32, h as f32), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_font_smoothing(mode);
        attach_text(&mut rt.text.atlas);
        assert_eq!(rt.text.atlas.outlines.support(), Support::MasksOnly);
        assert!(!rt.text.draws_outlines(), "{mode:?} on CPU must not draw per-pixel outlines");

        let mut painter = CpuPainter::new(1);
        let mut buf = vec![0u8; (w * h * 4) as usize];

        rt.frame(0.0);
        assert!(rt.text.atlas.has_pending_fills(), "{mode:?} on CPU must queue masks for fill_masks");
        assert!(painter.fill_masks(&mut rt.text.atlas).masks > 0);
        let glyph_count = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).count();
        assert!(glyph_count > 0);
        assert!(rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).all(|g| g.radii[3] == 0.0));
        let masks0 = rt.text.atlas.glyph_entries();
        let rest_scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), rt.clear_color());
        assert_eq!(rest_scene.needs_gpu(), None);
        painter.paint(&rest_scene, &mut Target::new(&mut buf, w, h)).expect("resting CPU Windfoil frame");

        // Integer-step scroll: keeps Emit::Atlas and preserves PaintKeep fast scroll shift.
        let mut max_kept = 0usize;
        for step in 1..=5 {
            rt.wheel(100.0, 90.0, -4.0);
            rt.frame(1.0 / 120.0);
            max_kept = max_kept.max(rt.paint_keep_last_kept());
            let glyphs: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
            assert!(!glyphs.is_empty());
            assert!(
                glyphs.iter().all(|g| g.radii[3] == 0.0),
                "{mode:?} integer step={step}: CPU Windfoil scroll must stay on Emit::Atlas"
            );
            painter.fill_masks(&mut rt.text.atlas);
            let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), rt.clear_color());
            assert_eq!(scene.needs_gpu(), None);
            painter.paint(&scene, &mut Target::new(&mut buf, w, h)).expect("CPU Windfoil scroll frame");
            assert_eq!(rt.paint_keep_mismatches(), 0, "{mode:?} integer step={step}: PaintKeep mismatch");
        }
        assert!(max_kept > 0, "{mode:?}: CPU Windfoil scroll must preserve fast scroll shift");

        // Fractional subpixel glide: still emits cached atlas quads with zero Emit::Outline.
        for step in 1..=6 {
            rt.wheel(100.0, 90.0, -0.22);
            rt.frame(1.0 / 160.0);
            let glyphs: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect();
            assert!(!glyphs.is_empty());
            assert!(
                glyphs.iter().all(|g| g.radii[3] == 0.0),
                "{mode:?} glide step={step}: CPU Windfoil glide must stay on Emit::Atlas"
            );
            painter.fill_masks(&mut rt.text.atlas);
            let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), rt.clear_color());
            assert_eq!(scene.needs_gpu(), None);
            painter.paint(&scene, &mut Target::new(&mut buf, w, h)).expect("CPU Windfoil glide frame");
            assert_eq!(rt.paint_keep_mismatches(), 0, "{mode:?} glide step={step}: PaintKeep mismatch");
        }
        let added = rt.text.atlas.glyph_entries() - masks0;
        assert!(
            added <= glyph_count * crate::text::GLIDE_PHASES as usize,
            "{mode:?}: CPU Windfoil atlas mask growth must stay bounded ({added} added for {glyph_count} glyphs)"
        );
    }
}

#[test]
fn cpu_renderer_rigid_glide_unit_snaps_to_whole_pixels_without_easing() {
    let id = rune_motion::NodeId(201);
    let mut g = super::Glides::default();
    g.set_cpu_integer_rigid(true);

    // Resting and moving frames on CPU always snap to whole physical pixels with zero glide/easing.
    for (frame, y) in [10.35_f32, 10.75, 11.55, 12.15, 12.60].into_iter().enumerate() {
        g.begin_frame(frame as f64 / 120.0, [800.0, 600.0]);
        let (corr, gliding) = g.rigid_glide(id, [0.0, y], [false, frame > 0], [false, false], true);
        assert_eq!(corr, [0.0, 0.0], "frame={frame}: CPU rigid_glide must emit zero subpixel corr");
        assert_eq!(gliding, [false, false], "frame={frame}: CPU rigid_glide must disable gliding");
        assert!(!g.easing(), "frame={frame}: CPU rigid_glide must not schedule easing frames");
        assert!(!g.has_active_rigid(id), "frame={frame}: CPU rigid_glide must stay at Rest");
        let shift = super::rigid_shift_px([0.0, y], corr, gliding);
        assert!(whole(shift[0]) && whole(shift[1]), "frame={frame}: shift must be integer: {shift:?}");
        assert_eq!(shift[1], (y + 0.5).floor(), "frame={frame}: expected round({y})");
    }

    // `settle_rigid` and `seed_moving_rigid` stay inert at Rest under CPU integer rigid mode.
    g.settle_rigid(id);
    let id2 = rune_motion::NodeId(202);
    g.seed_moving_rigid(id2, [0.0, 5.25]);
    assert!(!g.easing());
    assert!(!g.has_active_rigid(id));
    assert!(!g.has_active_rigid(id2));

    // Handing over back to GPU resumes continuous subpixel RigidGlide smoothly from recorded raw.
    g.set_cpu_integer_rigid(false);
    g.begin_frame(5.0 / 120.0, [800.0, 600.0]);
    let (corr_gpu, gl_gpu) = g.rigid_glide(id, [0.0, 13.05], [false, true], [false, false], true);
    assert_eq!(gl_gpu, [false, true], "GPU handover must resume subpixel RigidGlide");
    let shift_gpu = super::rigid_shift_px([0.0, 13.05], corr_gpu, gl_gpu)[1];
    assert!(!whole(shift_gpu), "GPU handover must allow fractional position: {shift_gpu}");
}

#[test]
fn cpu_renderer_scroll_emits_integer_shifts_zero_subpy_and_hits_cpu_scroll_blitter_while_gpu_glides() {
    use crate::render::cpu_boot::{CpuPainter, Scene, Target, attach_text};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(320.0, 256.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..32).map(|i| {
                let alpha = if i == 2 { 0.85 } else { 0.45 };
                let shade = 0.15 + (i as f32) * 0.02;
                el().key(format!("r{i}"))
                    .size(320.0, 28.0)
                    .fill(Color { r: shade, g: 0.25, b: 0.35, a: alpha })
                    .child(text("Scroll row").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE))
            }))
    }

    let scale = 1.25_f32;
    let (w, h) = (400_u32, 320_u32);

    // 1. GPU keeps full continuous 1/64-px subpixel RigidGlide during wheel scroll.
    let mut rt_gpu = Runtime::new((), view, (320.0, 256.0), Env::new(true, scale));
    rt_gpu.set_system_reduced_motion(false);
    rt_gpu.set_wheel_glide(true);
    rt_gpu.set_wheel_curve(WheelCurve::FastStart);
    rt_gpu.frame(0.0);
    rt_gpu.pointer_move(100.0, 100.0);
    rt_gpu.wheel_event(WheelEvent::new(0.0, -40.0).at(100.0, 100.0).notch(true));
    let mut gpu_frac_frames = 0usize;
    for _ in 0..80 {
        let moving = rt_gpu.frame(1.0 / 120.0);
        if !whole(fill_y_by_alpha(&rt_gpu, 0.85)) {
            gpu_frac_frames += 1;
        }
        if !moving {
            break;
        }
    }
    assert!(
        gpu_frac_frames >= 3,
        "RendererKind::Gpu must retain continuous subpixel RigidGlide, got {gpu_frac_frames} fractional frames"
    );

    // 2. CPU snaps rigid scroll to whole physical pixels (`dy.fract() == 0.0`, `glide == [0.0; 2]`),
    //    keeps `subpy == 0` constant (zero new vertical glyph masks), hits `PaintKeep`, and unlocks
    //    `CpuPainter`'s whole-pixel tile scroll blitter.
    let mut rt_cpu = Runtime::new((), view, (320.0, 256.0), Env::new(true, scale));
    rt_cpu.set_renderer_kind(RendererKind::Cpu);
    rt_cpu.set_system_reduced_motion(false);
    rt_cpu.set_wheel_glide(true);
    rt_cpu.set_wheel_curve(WheelCurve::FastStart);
    rt_cpu.set_font_smoothing(FontSmoothing::Windfoil);
    attach_text(&mut rt_cpu.text.atlas);

    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    rt_cpu.frame(0.0);
    assert!(painter.fill_masks(&mut rt_cpu.text.atlas).masks > 0);
    let masks0 = rt_cpu.text.atlas.glyph_entries();
    let rest_scene = Scene::new(&rt_cpu.instances, &rt_cpu.text.atlas, &rt_cpu.images, (w, h), rt_cpu.clear_color());
    assert_eq!(rest_scene.needs_gpu(), None);
    painter.paint(&rest_scene, &mut Target::new(&mut buf, w, h)).expect("CPU resting scroll frame");

    rt_cpu.pointer_move(100.0, 100.0);
    rt_cpu.wheel_event(WheelEvent::new(0.0, -40.0).at(100.0, 100.0).notch(true));

    let mut prev_y = fill_y_by_alpha(&rt_cpu, 0.85);
    assert!(whole(prev_y), "CPU resting frame starts on whole pixel: {prev_y}");
    let mut moved_frames = 0usize;
    let mut scroll_blits = 0usize;
    let mut max_kept = 0usize;
    for step in 1..=80 {
        let moving = rt_cpu.frame(1.0 / 120.0);
        let y = fill_y_by_alpha(&rt_cpu, 0.85);
        let dy = y - prev_y;
        assert!(whole(y), "step={step}: CPU scroll rect y must stay whole physical pixel: {y}");
        assert!(whole(dy), "step={step}: CPU scroll dy must stay exact integer: {dy}");
        assert!(
            rt_cpu
                .instances
                .iter()
                .filter(|i| i.params[1] == KIND_GLYPH)
                .all(|g| whole(g.rect[1]) && g.radii[3] == 0.0),
            "step={step}: CPU scroll glyphs must stay integer-positioned Emit::Atlas"
        );
        assert_eq!(
            painter.fill_masks(&mut rt_cpu.text.atlas).masks,
            0,
            "step={step}: CPU scroll must keep subpy == 0 with zero extra vertical glyph mask fills"
        );
        assert_eq!(
            rt_cpu.text.atlas.glyph_entries(),
            masks0,
            "step={step}: CPU scroll must not populate extra GLIDE_PHASES glyph masks"
        );
        let scene = Scene::new(&rt_cpu.instances, &rt_cpu.text.atlas, &rt_cpu.images, (w, h), rt_cpu.clear_color());
        assert_eq!(scene.needs_gpu(), None);
        let painted = painter.paint(&scene, &mut Target::new(&mut buf, w, h)).expect("CPU scroll frame");
        if dy != 0.0 {
            moved_frames += 1;
            max_kept = max_kept.max(rt_cpu.paint_keep_last_kept());
            if let Some((_, (bdx, bdy))) = painted.scrolled {
                assert_eq!(bdx, 0);
                assert_eq!(bdy, dy as i32);
                assert!(
                    painted.dirty_tiles < painted.tiles,
                    "step={step}: scroll blit must repaint fewer than all {} tiles (got {})",
                    painted.tiles,
                    painted.dirty_tiles
                );
                scroll_blits += 1;
            }
        }
        assert_eq!(rt_cpu.paint_keep_mismatches(), 0, "step={step}: PaintKeep mismatch");
        prev_y = y;
        if !moving {
            break;
        }
    }
    assert!(moved_frames >= 3, "expected multiple CPU scroll steps, got {moved_frames}");
    assert!(scroll_blits >= 3, "expected CpuPainter scroll blits on CPU scroll, got {scroll_blits}/{moved_frames}");
    assert!(max_kept > 0, "expected PaintKeep shift reuse on CPU scroll");
}

#[test]
fn rigid_glide_hold_corr_keeps_resting_grid_phase_across_growth_travel() {
    let id = rune_motion::NodeId(103);
    let mut g = super::Glides::default();
    // Resting at half-pixel offset -2427.50 px (scale 1.25): rest_corr = +0.50 px.
    g.begin_frame(0.0, [800.0, 600.0]);
    let (_, gl0) = g.rigid_glide_with(id, [0.0, -2427.5], [false, false], [false, false], [false, false], true);
    assert_eq!(gl0, [false, false]);

    // Pinned growth moves by > 1 px while holding its resting pixel phase (+0.50 px).
    g.begin_frame(1.0 / 60.0, [800.0, 600.0]);
    let (c1, gl1) = g.rigid_glide_with(id, [0.0, -1592.5], [false, true], [false, false], [false, true], true);
    assert_eq!(gl1, [false, true]);
    assert!((c1[1] - 0.5).abs() < 1e-4, "must hold resting +0.50 px phase during growth: {c1:?}");

    // Continues gliding sub-pixel while keeping constant +0.50 px phase.
    g.begin_frame(2.0 / 60.0, [800.0, 600.0]);
    let (c2, gl2) = g.rigid_glide_with(id, [0.0, -1380.25], [false, true], [false, false], [false, true], true);
    assert_eq!(gl2, [false, true]);
    assert!((c2[1] - 0.5).abs() < 1e-4, "must hold +0.50 px phase mid-glide: {c2:?}");

    // Growth lands at -1167.50 px (rest_corr = +0.50 px): lands directly at Rest with zero RIGID_SETTLE drift.
    g.begin_frame(3.0 / 60.0, [800.0, 600.0]);
    let (_, gl3) = g.rigid_glide_with(id, [0.0, -1167.5], [false, false], [false, false], [false, false], true);
    assert_eq!(gl3, [false, false]);
    assert!(!g.easing(), "matching rest phase must not enter RIGID_SETTLE");
}

#[test]
fn rigid_glide_target_locked_hold_corr_aligns_before_settle() {
    let id = rune_motion::NodeId(104);
    let mut g = super::Glides::default();
    g.begin_frame(0.0, [800.0, 600.0]);
    let (_, gl0) = g.rigid_glide_targeted(id, [0.0, -1592.5], [false, false], [false, false], [false, false], [None, None], true);
    assert_eq!(gl0, [false, false]);
    // Commit frame (delta = 0): holds starting +0.50 px phase with zero frame-0 jump.
    g.begin_frame(1.0 / 60.0, [800.0, 600.0]);
    let (c1, gl1) = g.rigid_glide_targeted(id, [0.0, -1592.5], [false, true], [false, false], [false, true], [None, Some(-1168.51)], true);
    assert_eq!(gl1, [false, true]);
    assert!((c1[1] - 0.5).abs() < 1e-4, "frame-0 must hold +0.50 px phase: {c1:?}");
    // Early travel blends smoothly toward resting target phase (-0.49 px).
    g.begin_frame(2.0 / 60.0, [800.0, 600.0]);
    let (c2, _) = g.rigid_glide_targeted(id, [0.0, -1592.0], [false, true], [false, false], [false, true], [None, Some(-1168.51)], true);
    assert!(c2[1] < 0.5 && c2[1] > -0.49, "mid-release must blend toward target phase: {c2:?}");
    // Active motion reaches resting target raw (-1168.51 px) already aligned to -0.49 px.
    g.begin_frame(3.0 / 60.0, [800.0, 600.0]);
    let (c3, _) = g.rigid_glide_targeted(id, [0.0, -1168.51], [false, true], [false, false], [false, true], [None, Some(-1168.51)], true);
    assert!((c3[1] - (-0.49)).abs() < 1e-3, "must reach target -0.49 px during motion: {c3:?}");
    // Settle frame (moving_hint flips true -> false at rest) lands directly at Rest with zero Settling drift.
    g.begin_frame(4.0 / 60.0, [800.0, 600.0]);
    let (_, gl4) = g.rigid_glide_targeted(id, [0.0, -1168.51], [false, false], [false, false], [false, false], [None, None], true);
    assert_eq!(gl4, [false, false]);
    assert!(!g.easing(), "target-locked hold_corr must land directly at Rest without RIGID_SETTLE");
}
