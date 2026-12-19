//! Unit and bit-exact parity tests for `shift::plan` under constant 1/64-quantized `rigid_corr`
//! and high-velocity fallback `WheelEase` snapping.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::el::{GrowthSpec, ScrollSpec};
use crate::render::{Instance, KIND_GLYPH, KIND_RECT, KIND_SHADOW};
use crate::text::outline::Support;
use crate::runtime::paint::pixel_snap::{Glides, Parent, RIGID_SETTLE, Rest, quantize_px};
use crate::{
    Color, Cx, El, Env, FontSmoothing, Icon, Runtime, TextStyle, WheelCurve, WheelEvent, col, el,
    icon, row, text,
};

use super::{
    HAS_ATLAS_GLYPH, HAS_CLIPPED_SHADOW, HAS_NON_UNIFORM_SCROLL_CHILD, HAS_OUTLINE_GLYPH,
    HAS_SUB_HALF_PX, HAS_TRUE_OUTLINE, INNER_CLIP, InhCold, SHIFT_VIS, ShiftMode,
    reset_shifted_sibling_bulk_copy_stats, rigid_corr_shift_safe, rigid_corr_transition_safe,
    shifted_sibling_bulk_copy_stats, siblings,
};

fn assert_instances_byte_identical<S: 'static>(
    copied: &Runtime<S>,
    fresh: &Runtime<S>,
    label: &str,
) {
    let a = bytemuck::cast_slice::<Instance, u8>(&copied.instances);
    let b = bytemuck::cast_slice::<Instance, u8>(&fresh.instances);
    assert_eq!(
        copied.instances.len(),
        fresh.instances.len(),
        "{label}: instance count mismatch ({} vs {})",
        copied.instances.len(),
        fresh.instances.len(),
    );
    assert_eq!(a, b, "{label}: shifted PaintKeep instances diverged from fresh paint");
}

#[test]
fn rigid_corr_shift_safe_allows_constant_quantized_corr_and_rejects_unquantized_or_changed() {
    let base = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [0.0, 0.0],
        ..InhCold::DEFAULT
    };
    assert!(rigid_corr_shift_safe(&base, &base, &base));

    // Constant 1/64-px quantized non-zero correction (as produced by `hold_corr = round(raw) - raw`).
    let q_corr = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [-0.125, 0.375],
        ..InhCold::DEFAULT
    };
    assert!(rigid_corr_shift_safe(&q_corr, &q_corr, &q_corr));

    // Negative zero matches positive zero.
    let neg_zero = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [-0.0, 0.25],
        ..InhCold::DEFAULT
    };
    let pos_zero = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [0.0, 0.25],
        ..InhCold::DEFAULT
    };
    assert!(rigid_corr_shift_safe(&neg_zero, &pos_zero, &pos_zero));

    // Unquantized intermediate ease correction must be rejected to prevent 1-ULP shift drift.
    let unquantized = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [0.0, 0.137],
        ..InhCold::DEFAULT
    };
    assert!(!rigid_corr_shift_safe(&unquantized, &unquantized, &unquantized));

    // Non-finite values must be rejected.
    let inf_corr = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [0.0, f32::INFINITY],
        ..InhCold::DEFAULT
    };
    assert!(!rigid_corr_shift_safe(&inf_corr, &inf_corr, &inf_corr));
    let nan_corr = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [f32::NAN, 0.0],
        ..InhCold::DEFAULT
    };
    assert!(!rigid_corr_shift_safe(&nan_corr, &nan_corr, &nan_corr));

    // Changed correction or gliding flags between frames or outgoing scroll cold must be rejected.
    let other_corr = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [-0.125, 0.25],
        ..InhCold::DEFAULT
    };
    assert!(!rigid_corr_shift_safe(&q_corr, &other_corr, &q_corr));
    assert!(!rigid_corr_shift_safe(&q_corr, &q_corr, &other_corr));

    let other_gliding = InhCold {
        rigid_gliding: [false, false],
        rigid_corr: [-0.125, 0.375],
        ..InhCold::DEFAULT
    };
    assert!(!rigid_corr_shift_safe(&q_corr, &other_gliding, &q_corr));
    assert!(!rigid_corr_shift_safe(&q_corr, &q_corr, &other_gliding));
}

#[test]
fn shift_plan_reuses_rows_under_constant_quantized_rigid_corr_with_bit_exact_parity() {
    struct State {
        grow_h: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut stack = col().key("stack").w_full().growth(GrowthSpec::default());
        // Odd integer first row height (25.0 pt @ 1.25x -> `st.max = 117.0 pt = 146.25 px`)
        // avoids Taffy logical-point rounding while putting the pinned bottom scroll offset on a
        // fractional 1/64-px phase so `hold_corr` holds constant non-zero `rigid_corr[1] = +0.25`
        // across every frame of the growth climb.
        stack = stack.child(
            el().key("phase-pad")
                .size(220.0, 25.0)
                .fill(Color::WHITE.alpha(0.2)),
        );
        for i in 0..10 {
            let row_el = if i == 9 {
                el().key("growing")
                    .size(220.0, s.grow_h)
                    .fill(Color::WHITE.alpha(0.35))
            } else if i == 5 {
                el().key("plain-card")
                    .size(220.0, 26.0)
                    .fill(Color { r: 0.2, g: 0.4, b: 0.7, a: 0.85 })
                    .border(1.0, Color::WHITE.alpha(0.4))
            } else if i == 6 {
                el().key("text-card")
                    .size(220.0, 26.0)
                    .fill(Color { r: 0.3, g: 0.5, b: 0.4, a: 0.75 })
                    .child(
                        text("Pinned growth outline row")
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    )
            } else {
                el().key(format!("pad-{i}"))
                    .size(220.0, 28.0)
                    .fill(Color::WHITE.alpha(0.15))
            };
            stack = stack.child(row_el);
        }
        col().size(240.0, 180.0).child(
            col().key("scroll")
                .size(240.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(stack),
        )
    }

    let scale = 1.25_f32;
    let vp = (240.0, 180.0);
    let mut rts = [(); 3].map(|_| Runtime::new(State { grow_h: 24.0 }, view, vp, Env::new(true, scale)));
    for r in &mut rts {
        r.set_system_reduced_motion(false);
        r.set_font_smoothing(FontSmoothing::WindfoilChromium);
        r.text.atlas.outlines.set_support(Support::Drawn);
        r.frame(0.0);
    }
    let [mut strict, mut copy, mut fresh] = rts;
    strict.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|s, _| s.grow_h = 96.0);
    }

    let mut nonzero_corr_kept_frames = 0usize;
    let mut saw_outline_under_corr = false;
    #[cfg(debug_assertions)]
    let mut saw_plain_card_verify_shift = false;
    #[cfg(debug_assertions)]
    let mut saw_text_card_verify_shift = false;

    for step in 1..=60 {
        strict.frame(1.0 / 120.0);
        let moving = copy.frame(1.0 / 120.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 120.0);

        let label = format!("hold_corr step={step}");
        assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict PaintKeep mismatch");
        assert_instances_byte_identical(&copy, &fresh, &label);

        if let Some(card_idx) = copy.tree.nodes.iter().position(|n| n.named("plain-card")) {
            let cold = copy.paint.inh_cold_of(&copy.paint.inh_scratch[card_idx]);
            if cold.rigid_gliding[1] && cold.rigid_corr[1] != 0.0 && copy.paint_keep_last_kept() > 0 {
                nonzero_corr_kept_frames += 1;
                if copy
                    .instances
                    .iter()
                    .any(|q| q.params[1] == KIND_GLYPH && q.radii[3] == 1.0)
                {
                    saw_outline_under_corr = true;
                }
            }
        }
        #[cfg(debug_assertions)]
        {
            let plain_idx = strict.tree.nodes.iter().position(|n| n.named("plain-card")).unwrap();
            let text_idx = strict.tree.nodes.iter().position(|n| n.named("text-card")).unwrap();
            let text_cold = strict.paint.inh_cold_of(&strict.paint.inh_scratch[text_idx]);
            if text_cold.rigid_gliding[1] && text_cold.rigid_corr[1] != 0.0 {
                if let Some(plan) = strict.paint.keep.or_init().verify_shift[plain_idx]
                    && plan.mode == ShiftMode::Visible
                    && (plan.flags & (HAS_ATLAS_GLYPH | HAS_OUTLINE_GLYPH)) == 0
                {
                    saw_plain_card_verify_shift = true;
                }
                if let Some(plan) = strict.paint.keep.or_init().verify_shift[text_idx]
                    && plan.mode == ShiftMode::Visible
                    && (plan.flags & HAS_OUTLINE_GLYPH) != 0
                {
                    saw_text_card_verify_shift = true;
                }
            }
        }
        if !moving {
            break;
        }
    }

    assert!(
        nonzero_corr_kept_frames >= 3,
        "expected PaintKeep shift reuse under constant quantized non-zero rigid_corr, got {nonzero_corr_kept_frames} frames"
    );
    assert!(
        saw_outline_under_corr,
        "expected Windfoil outline glyphs to remain active and bit-exact under constant quantized rigid_corr"
    );
    #[cfg(debug_assertions)]
    {
        assert!(
            saw_plain_card_verify_shift,
            "expected plain-card subtree to hit ShiftMode::Visible verify_shift under unchanged nonzero rigid_corr"
        );
        assert!(
            saw_text_card_verify_shift,
            "expected text-card outline subtree to hit ShiftMode::Visible verify_shift under unchanged nonzero rigid_corr"
        );
    }
}

#[test]
fn fallback_wheel_ease_snap_and_tail_transitions_keep_bit_exact_paint_keep_parity() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(280.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..44).map(|i| {
                let alpha = if i == 5 { 0.85 } else { 0.2 };
                el().key(format!("row-{i}"))
                    .size(260.0, 26.0)
                    .fill(Color { r: 0.25, g: 0.35, b: 0.5, a: alpha })
                    .border(1.0, Color::WHITE.alpha(0.3))
                    .child(
                        text(format!("Parity row {i:02}"))
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    )
            }))
    }

    let vp = (280.0, 220.0);
    for scale in [1.0_f32, 1.25, 1.5, 2.0] {
        let mut rts = [(); 3].map(|_| Runtime::new((), view, vp, Env::new(true, scale)));
        for r in &mut rts {
            r.set_system_reduced_motion(false);
            r.set_wheel_glide(true);
            r.set_wheel_curve(WheelCurve::Chromium);
            r.set_font_smoothing(FontSmoothing::WindfoilChromium);
            r.text.atlas.outlines.set_support(Support::Drawn);
            r.frame(0.0);
            r.pointer_move(120.0, 110.0);
            r.frame(1.0 / 120.0);
        }
        let [mut strict, mut copy, mut fresh] = rts;
        strict.set_paint_keep_strict(true);
        copy.set_paint_keep_copies(true);

        for r in [&mut strict, &mut copy, &mut fresh] {
            r.wheel_event(WheelEvent::new(0.0, -100.0).at(120.0, 110.0).notch(true));
        }

        let mut kept_frames = 0usize;
        let mut frac_tail_frames = 0usize;
        for step in 1..=90 {
            strict.frame(1.0 / 120.0);
            let moving = copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            let label = format!("wheel parity scale={scale} step={step}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict mismatch");
            assert_instances_byte_identical(&copy, &fresh, &label);

            if copy.paint_keep_last_kept() > 0 {
                kept_frames += 1;
            }
            if let Some(marker) = copy
                .instances
                .iter()
                .find(|q| q.params[1] == KIND_RECT && (q.fill[3] - 0.85).abs() < 0.02)
                && marker.rect[1].fract() != 0.0
            {
                frac_tail_frames += 1;
            }
            if !moving {
                break;
            }
        }
        assert!(
            kept_frames >= 8,
            "scale={scale}: expected >= 8 PaintKeep frames across fast wheel glide, got {kept_frames}"
        );
        assert!(
            frac_tail_frames >= 1,
            "scale={scale}: expected smooth fractional settle tail frames, got {frac_tail_frames}"
        );
    }
}

static TEST_ICON: Icon = Icon {
    name: "test-shift-quote",
    view: 16.0,
    body: r#"<path d="M3 4h4v5H3zm6 0h4v5H9z" stroke="currentColor" stroke-width="1.5" fill="none"/>"#,
};

struct ScopedScrollPixelSnap(Option<Option<bool>>);

impl ScopedScrollPixelSnap {
    fn set(val: Option<bool>) -> Self {
        use rune_runtime_paint::runtime::paint::build::scroll_pose::rigid::TEST_SCROLL_PIXEL_SNAP;
        let prev = TEST_SCROLL_PIXEL_SNAP.with(|c| c.replace(Some(val)));
        Self(prev)
    }
}

impl Drop for ScopedScrollPixelSnap {
    fn drop(&mut self) {
        use rune_runtime_paint::runtime::paint::build::scroll_pose::rigid::TEST_SCROLL_PIXEL_SNAP;
        TEST_SCROLL_PIXEL_SNAP.with(|c| c.set(self.0));
    }
}

#[test]
fn rigid_corr_transition_safe_and_settling_quantize_to_sixty_fourth_px() {
    let old = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [0.0, 0.0],
        ..InhCold::DEFAULT
    };
    let next = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [0.0, 0.125],
        ..InhCold::DEFAULT
    };
    assert!(rigid_corr_transition_safe(&next, &old, &old));

    let neg_zero = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [-0.0, -0.25],
        ..InhCold::DEFAULT
    };
    let pos_zero = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [0.0, -0.25],
        ..InhCold::DEFAULT
    };
    assert!(rigid_corr_transition_safe(&next, &neg_zero, &pos_zero));

    let unquantized = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [0.0, 0.137],
        ..InhCold::DEFAULT
    };
    assert!(!rigid_corr_transition_safe(&unquantized, &old, &old));
    assert!(!rigid_corr_transition_safe(&next, &unquantized, &unquantized));

    let too_large = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [0.0, 1.25],
        ..InhCold::DEFAULT
    };
    assert!(!rigid_corr_transition_safe(&too_large, &old, &old));
    assert!(!rigid_corr_transition_safe(&next, &too_large, &too_large));

    let mismatch_enter = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [0.0, 0.0625],
        ..InhCold::DEFAULT
    };
    assert!(!rigid_corr_transition_safe(&next, &old, &mismatch_enter));

    let not_gliding = InhCold {
        rigid_gliding: [false, false],
        rigid_corr: [0.0, 0.125],
        ..InhCold::DEFAULT
    };
    assert!(!rigid_corr_transition_safe(&not_gliding, &old, &old));
    assert!(!rigid_corr_transition_safe(&next, &not_gliding, &old));

    let non_finite = InhCold {
        rigid_gliding: [false, true],
        rigid_corr: [f32::NAN, 0.0],
        ..InhCold::DEFAULT
    };
    assert!(!rigid_corr_transition_safe(&non_finite, &old, &old));

    // Smoothstep `Settling` output must lie strictly on the 1/64 px grid on every frame.
    let id = rune_motion::NodeId(901);
    let mut g = Glides::default();
    g.begin_frame(0.0, [800.0, 600.0]);
    let _ = g.rigid_glide(id, [0.0, 0.0], [false, false], [false, false], true);
    g.begin_frame(1.0 / 120.0, [800.0, 600.0]);
    let (c_move, gl_move) = g.rigid_glide(id, [0.0, -12.5], [false, true], [false, false], true);
    assert_eq!(gl_move, [false, true]);
    assert_eq!(c_move[1], 0.0);

    let mut settle_steps = 0usize;
    let mut distinct_transitions = 0usize;
    let mut prev_c = 0.0_f32;
    for k in 0..=20 {
        let t = 2.0 / 120.0 + k as f64 / 120.0;
        g.begin_frame(t, [800.0, 600.0]);
        let (c, gl) = g.rigid_glide(id, [0.0, -12.5], [false, false], [false, false], true);
        assert_eq!(
            quantize_px(c[1]),
            c[1],
            "settle step {k} (t={t}): corr={} not on 1/64 px grid",
            c[1]
        );
        if gl[1] {
            settle_steps += 1;
            if k > 0 && c[1] != prev_c {
                distinct_transitions += 1;
            }
            assert!(c[1] >= prev_c && c[1] <= 0.5, "non-monotone settle corr {prev_c} -> {}", c[1]);
            prev_c = c[1];
        } else if t >= 2.0 / 120.0 + RIGID_SETTLE {
            break;
        }
    }
    assert!(settle_steps >= 6, "expected multiple settling frames, got {settle_steps}");
    assert!(
        distinct_transitions >= 4,
        "expected distinct quantized settle transitions, got {distinct_transitions}"
    );
    assert!(!g.easing(), "settling must return to Rest after RIGID_SETTLE");
}

#[test]
fn svg_icon_and_outline_row_reuses_fractional_shifts_and_quantized_settle_transitions() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(280.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24).map(|i| {
                if i == 3 {
                    row()
                        .key("icon-row")
                        .size(260.0, 28.0)
                        .px(8.0)
                        .gap(6.0)
                        .center_y()
                        .fill(Color { r: 0.2, g: 0.35, b: 0.55, a: 0.85 })
                        .border(1.0, Color::WHITE.alpha(0.35))
                        .child(icon(&TEST_ICON, 16.0).key("icon-leaf").color(Color::WHITE))
                        .child(
                            text("Icon + outline row")
                                .font(TextStyle::new(13.0, 500.0))
                                .color(Color::WHITE),
                        )
                } else if i == 4 {
                    el().key("icon-only-row")
                        .size(260.0, 28.0)
                        .px(8.0)
                        .fill(Color { r: 0.25, g: 0.4, b: 0.35, a: 0.8 })
                        .child(icon(&TEST_ICON, 16.0).key("icon-only-leaf").color(Color::WHITE))
                } else {
                    el().key(format!("pad-{i}"))
                        .size(260.0, 28.0)
                        .fill(Color::WHITE.alpha(0.15))
                }
            }))
    }

    let vp = (280.0, 220.0);
    for (scale, target_y) in [(1.25_f32, 10.0_f32), (1.5_f32, 7.0_f32)] {
        let mut rts = [(); 3].map(|_| Runtime::new((), view, vp, Env::new(true, scale)));
        for r in &mut rts {
            r.set_system_reduced_motion(false);
            r.set_font_smoothing(FontSmoothing::WindfoilChromium);
            r.text.atlas.outlines.set_support(Support::Drawn);
            r.frame(0.0);
        }
        let [mut strict, mut copy, mut fresh] = rts;
        strict.set_paint_keep_strict(true);
        copy.set_paint_keep_copies(true);

        assert!(
            copy.instances
                .iter()
                .any(|q| q.params[1] == KIND_GLYPH && q.radii[3] == 0.0 && q.uv[2] == 0.0),
            "scale={scale}: expected unfiltered monochrome SVG icon quad at rest"
        );

        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|_, tx| tx.scroll_to("scroll", 0.0, target_y));
        }

        let mut saw_filtered_icon = false;
        let mut saw_outline_glyph = false;
        let mut saw_corr_transitions = 0usize;
        let mut prev_corr_y: Option<f32> = None;
        #[cfg(debug_assertions)]
        let mut icon_row_frac_hits = 0usize;
        #[cfg(debug_assertions)]
        let mut icon_only_frac_hits = 0usize;
        #[cfg(debug_assertions)]
        let mut settle_corr_hits = 0usize;
        #[cfg(debug_assertions)]
        let mut s_prev_corr_y: Option<f32> = None;

        for step in 1..=240 {
            strict.frame(1.0 / 120.0);
            let moving = copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            let label = format!("icon+outline scale={scale} step={step}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict PaintKeep mismatch");
            assert_instances_byte_identical(&copy, &fresh, &label);

            if copy
                .instances
                .iter()
                .any(|q| q.params[1] == KIND_GLYPH && q.radii[3] == 0.0 && q.uv[2] > 0.0)
            {
                saw_filtered_icon = true;
            }
            if copy
                .instances
                .iter()
                .any(|q| q.params[1] == KIND_GLYPH && q.radii[3] == 1.0)
            {
                saw_outline_glyph = true;
            }

            let c_idx = copy.tree.nodes.iter().position(|n| n.named("icon-row")).unwrap();
            let c_cold = copy.paint.inh_cold_of(&copy.paint.inh_scratch[c_idx]);
            if c_cold.rigid_gliding[1] {
                let cy = c_cold.rigid_corr[1];
                assert_eq!(
                    quantize_px(cy),
                    cy,
                    "{label}: rigid_corr[1]={cy} must sit on 1/64 px grid"
                );
                if prev_corr_y.is_some_and(|pc| pc != cy) {
                    saw_corr_transitions += 1;
                }
                prev_corr_y = Some(cy);
            } else {
                prev_corr_y = None;
            }

            #[cfg(debug_assertions)]
            {
                let s_row = strict.tree.nodes.iter().position(|n| n.named("icon-row")).unwrap();
                let s_icon = strict
                    .tree
                    .nodes
                    .iter()
                    .position(|n| n.named("icon-only-row"))
                    .unwrap();
                let s_cold = strict.paint.inh_cold_of(&strict.paint.inh_scratch[s_row]);
                if s_cold.rigid_gliding[1] {
                    let cy = s_cold.rigid_corr[1];
                    let k = strict.paint.keep.or_init();
                    if (k.shift[s_row].flags & (HAS_OUTLINE_GLYPH | HAS_ATLAS_GLYPH)) == HAS_OUTLINE_GLYPH {
                        assert_ne!(k.shift[s_row].extra_flags & HAS_TRUE_OUTLINE, 0, "{label}: outline text row must set HAS_TRUE_OUTLINE");
                    }
                    assert_eq!(k.shift[s_icon].extra_flags & HAS_TRUE_OUTLINE, 0, "{label}: icon-only row must not set HAS_TRUE_OUTLINE");
                    if let Some(plan) = k.verify_shift[s_row]
                        && plan.mode == ShiftMode::Visible
                    {
                        if plan.shift_y.fract() != 0.0
                            && (plan.flags & HAS_ATLAS_GLYPH) == 0
                            && (plan.flags & HAS_OUTLINE_GLYPH) != 0
                        {
                            icon_row_frac_hits += 1;
                        }
                        if s_prev_corr_y.is_some_and(|pc| pc != cy)
                            && (plan.flags & HAS_OUTLINE_GLYPH) != 0
                        {
                            settle_corr_hits += 1;
                        }
                    }
                    if let Some(plan) = k.verify_shift[s_icon]
                        && plan.mode == ShiftMode::Visible
                        && plan.shift_y.fract() != 0.0
                        && (plan.flags & HAS_ATLAS_GLYPH) == 0
                        && (plan.flags & HAS_OUTLINE_GLYPH) != 0
                    {
                        icon_only_frac_hits += 1;
                    }
                    s_prev_corr_y = Some(cy);
                } else {
                    s_prev_corr_y = None;
                }
            }

            if !moving {
                break;
            }
        }

        assert!(saw_filtered_icon, "scale={scale}: expected filtered SVG icon quad while gliding");
        assert!(saw_outline_glyph, "scale={scale}: expected Windfoil outline glyphs while gliding");
        assert!(
            saw_corr_transitions >= 2,
            "scale={scale}: expected >= 2 quantized rigid_corr settle transitions, got {saw_corr_transitions}"
        );
        assert!(
            copy.instances
                .iter()
                .any(|q| q.params[1] == KIND_GLYPH && q.radii[3] == 0.0 && q.uv[2] == 0.0),
            "scale={scale}: expected SVG icon quad to return to unfiltered state after settling"
        );
        #[cfg(debug_assertions)]
        {
            assert!(
                icon_row_frac_hits >= 3,
                "scale={scale}: expected >= 3 fractional shifted-reuse hits on icon+outline row, got {icon_row_frac_hits}"
            );
            assert!(
                icon_only_frac_hits >= 3,
                "scale={scale}: expected >= 3 fractional shifted-reuse hits on icon-only row, got {icon_only_frac_hits}"
            );
            assert!(
                settle_corr_hits >= 2,
                "scale={scale}: expected >= 2 shifted-reuse hits across quantized rigid_corr transitions, got {settle_corr_hits}"
            );
        }
    }
}

#[test]
fn atlas_rasterized_text_still_misses_fractional_shifts_at_125x_and_150x() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let _snap_guard = ScopedScrollPixelSnap::set(Some(false));

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(280.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24).map(|i| {
                if i == 3 {
                    el().key("atlas-row")
                        .size(260.0, 28.0)
                        .fill(Color { r: 0.3, g: 0.3, b: 0.5, a: 0.85 })
                        .child(
                            text("Atlas rasterized text")
                                .font(TextStyle::new(13.0, 500.0))
                                .color(Color::WHITE),
                        )
                } else {
                    el().key(format!("pad-{i}"))
                        .size(260.0, 28.0)
                        .fill(Color::WHITE.alpha(0.15))
                }
            }))
    }

    let vp = (280.0, 220.0);
    for (scale, target_y) in [(1.25_f32, 10.0_f32), (1.5_f32, 7.0_f32)] {
        let mut rts = [(); 3].map(|_| Runtime::new((), view, vp, Env::new(true, scale)));
        for r in &mut rts {
            r.set_system_reduced_motion(false);
            r.set_font_smoothing(FontSmoothing::WindfoilChromium);
            r.text.atlas.outlines.set_support(Support::MasksOnly);
            r.frame(0.0);
        }
        let [mut strict, mut copy, mut fresh] = rts;
        strict.set_paint_keep_strict(true);
        copy.set_paint_keep_copies(true);

        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|_, tx| tx.scroll_to("scroll", 0.0, target_y));
        }

        let mut frac_frames = 0usize;
        let mut saw_atlas_flag = false;
        #[cfg(debug_assertions)]
        let mut atlas_row_frac_hits = 0usize;

        for step in 1..=240 {
            strict.frame(1.0 / 120.0);
            let moving = copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            let label = format!("atlas text scale={scale} step={step}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict PaintKeep mismatch");
            assert_instances_byte_identical(&copy, &fresh, &label);

            let s_row = strict.tree.nodes.iter().position(|n| n.named("atlas-row")).unwrap();
            let s_cold = strict.paint.inh_cold_of(&strict.paint.inh_scratch[s_row]);
            let k = strict.paint.keep.or_init();
            if (k.shift[s_row].flags & HAS_ATLAS_GLYPH) != 0 {
                saw_atlas_flag = true;
            }
            if s_cold.rigid_gliding[1]
                && copy.instances.iter().any(|q| {
                    q.params[1] == KIND_RECT
                        && (q.fill[3] - 0.85).abs() < 0.02
                        && q.rect[1].fract() != 0.0
                })
            {
                frac_frames += 1;
            }
            #[cfg(debug_assertions)]
            if let Some(plan) = k.verify_shift[s_row]
                && plan.mode == ShiftMode::Visible
                && plan.shift_y.fract() != 0.0
            {
                atlas_row_frac_hits += 1;
            }

            if !moving {
                break;
            }
        }

        assert!(saw_atlas_flag, "scale={scale}: expected atlas text row to carry HAS_ATLAS_GLYPH");
        assert!(
            frac_frames >= 3,
            "scale={scale}: expected >= 3 fractional gliding frames with atlas text, got {frac_frames}"
        );
        #[cfg(debug_assertions)]
        assert_eq!(
            atlas_row_frac_hits, 0,
            "scale={scale}: atlas-rasterized text must still miss fractional shifts"
        );
    }
}
fn new_windfoil_trio(view: fn(&(), &mut Cx<()>) -> El, vp: (f32, f32), scale: f32) -> [Runtime<()>; 3] {
    let mut rts = [(); 3].map(|_| Runtime::new((), view, vp, Env::new(true, scale)));
    for r in &mut rts {
        r.set_system_reduced_motion(false);
        r.set_font_smoothing(FontSmoothing::WindfoilChromium);
        r.text.atlas.outlines.set_support(Support::Drawn);
        r.frame(0.0);
    }
    rts[0].set_paint_keep_strict(true);
    rts[1].set_paint_keep_copies(true);
    rts
}

#[allow(clippy::too_many_arguments)]
fn check_guarded_glide(
    tag: &str,
    view: fn(&(), &mut Cx<()>) -> El,
    vp: (f32, f32),
    axis: usize,
    row_key: &str,
    want_flags: u16,
    want_extra: u8,
    saw_inst: impl Fn(&Instance) -> bool,
) {
    for (scale, target) in [(1.25_f32, 10.0_f32), (1.5_f32, 7.0_f32)] {
        let [mut strict, mut copy, mut fresh] = new_windfoil_trio(view, vp, scale);
        let (tx_x, tx_y) = if axis == 0 { (target, 0.0) } else { (0.0, target) };
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|_, tx| tx.scroll_to("scroll", tx_x, tx_y));
        }
        let (mut matched_inst, mut matched_flags) = (false, false);
        let (mut corr_transitions, mut prev_corr) = (0usize, None::<f32>);
        for step in 1..=240 {
            strict.frame(1.0 / 120.0);
            let moving = copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);
            let label = format!("{tag} scale={scale} step={step}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict PaintKeep mismatch");
            assert_instances_byte_identical(&copy, &fresh, &label);
            matched_inst |= copy.instances.iter().any(&saw_inst);
            let s_row = strict.tree.nodes.iter().position(|n| n.named(row_key)).unwrap();
            let s_cold = strict.paint.inh_cold_of(&strict.paint.inh_scratch[s_row]);
            let corr_changed = if s_cold.rigid_gliding[axis] {
                let c = s_cold.rigid_corr[axis];
                let changed = prev_corr.is_some_and(|pc| pc != c);
                if changed { corr_transitions += 1; }
                prev_corr = Some(c);
                changed
            } else {
                prev_corr = None;
                false
            };
            let k = strict.paint.keep.or_init();
            let s_sr = k.shift[s_row];
            matched_flags |= (s_sr.flags & want_flags) == want_flags
                && (s_sr.extra_flags & want_extra) == want_extra;
            #[cfg(debug_assertions)]
            if let Some(plan) = k.verify_shift[s_row] && plan.mode == ShiftMode::Visible {
                let sh = if axis == 0 { plan.shift_x } else { plan.shift_y };
                assert_eq!(sh.fract(), 0.0, "{label}: {row_key} took fractional shift {sh}");
                assert!(!corr_changed, "{label}: {row_key} reused across rigid_corr transition");
            }
            #[cfg(not(debug_assertions))]
            let _ = corr_changed;
            if !moving { break; }
        }
        assert!(matched_inst, "{tag} scale={scale}: expected target instance in frame");
        assert!(matched_flags, "{tag} scale={scale}: expected {row_key} guard flags");
        assert!(corr_transitions >= 2, "{tag} scale={scale}: expected >= 2 rigid_corr transitions, got {corr_transitions}");
    }
}

#[test]
fn narrow_sub_half_px_rect_guards_horizontal_rigid_corr_transitions() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let strip = row().children((0..24).map(|i| {
            if i == 2 {
                el().key("narrow-row")
                    .size(120.0, 60.0)
                    .fill(Color { r: 0.2, g: 0.35, b: 0.55, a: 0.85 })
                    .child(el().key("narrow-rect").absolute(8.0, 10.0).size(0.25, 16.0).fill(Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 }))
                    .child(text("Narrow").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE).absolute(16.0, 10.0))
            } else {
                el().key(format!("pad-{i}")).size(28.0, 60.0).fill(Color::WHITE.alpha(0.15))
            }
        }));
        col().key("scroll").size(280.0, 120.0).scroll_xy().child(strip)
    }
    check_guarded_glide(
        "narrow rect", view, (280.0, 120.0), 0, "narrow-row",
        SHIFT_VIS | HAS_OUTLINE_GLYPH | HAS_NON_UNIFORM_SCROLL_CHILD, HAS_SUB_HALF_PX,
        |q| q.params[1] == KIND_RECT && q.rect[2] > 0.0 && q.rect[2] < 0.5,
    );
}

#[test]
fn internally_clipped_opaque_shadow_skips_fractional_shift_and_rigid_corr_reuse() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let shadowed = el().key("clipped-shadow")
            .absolute(10.0, -12.0).size(160.0, 150.0).fill(Color::WHITE).shadow(1.0, 8.0, Color::BLACK);
        let clip_box = el().key("inner-clip")
            .absolute(0.0, 24.0).size(200.0, 140.0).clip_fade(0.0, 0.0, 0.0, 0.0).child(shadowed);
        let card = el().key("mixed-shadow-row").absolute(40.0, 70.0).size(280.0, 190.0)
            .child(text("Mixed shadow").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE).absolute(0.0, 0.0))
            .child(clip_box);
        col().key("scroll").size(360.0, 380.0).scroll(ScrollSpec { stick_bottom: false })
            .child(el().size(360.0, 900.0).child(card))
    }
    check_guarded_glide(
        "clipped shadow", view, (360.0, 380.0), 1, "mixed-shadow-row",
        SHIFT_VIS | INNER_CLIP | HAS_OUTLINE_GLYPH, HAS_CLIPPED_SHADOW,
        |q| q.params[1] == KIND_SHADOW && q.uv[2] < 0.0,
    );
}

#[test]
fn icon_only_shifted_and_unshifted_reuse_keeps_has_outlines_false() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("scroll").size(280.0, 220.0).scroll(ScrollSpec { stick_bottom: false }).children((0..24).map(|i| {
            if i == 4 {
                el().key("icon-only-row").size(260.0, 28.0).px(8.0)
                    .fill(Color { r: 0.25, g: 0.4, b: 0.35, a: 0.8 })
                    .child(icon(&TEST_ICON, 16.0).key("icon-only-leaf").color(Color::WHITE))
            } else {
                el().key(format!("pad-{i}")).size(260.0, 28.0).fill(Color::WHITE.alpha(0.15))
            }
        }))
    }

    for (scale, target_y) in [(1.25_f32, 10.0_f32), (1.5_f32, 7.0_f32)] {
        let [mut strict, mut copy, mut fresh] = new_windfoil_trio(view, (280.0, 220.0), scale);
        assert!(!copy.paint.keep.or_init().has_outlines, "scale={scale}: rest frame must not set has_outlines");
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|_, tx| tx.scroll_to("scroll", 0.0, target_y));
        }
        let (mut saw_icon_flag, mut checked_unshifted) = (false, false);
        #[cfg(debug_assertions)]
        let mut icon_only_frac_hits = 0usize;
        for step in 1..=240 {
            strict.frame(1.0 / 120.0);
            let moving = copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);
            let label = format!("icon-only has_outlines scale={scale} step={step}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict PaintKeep mismatch");
            assert_instances_byte_identical(&copy, &fresh, &label);
            assert!(!copy.paint.keep.or_init().has_outlines, "{label}: copy set has_outlines for icon-only scene");
            assert!(!strict.paint.keep.or_init().has_outlines, "{label}: strict set has_outlines for icon-only scene");
            let s_icon = strict.tree.nodes.iter().position(|n| n.named("icon-only-row")).unwrap();
            let k = strict.paint.keep.or_init();
            let s_sr = k.shift[s_icon];
            assert_eq!(s_sr.extra_flags & HAS_TRUE_OUTLINE, 0, "{label}: icon-only row must not set HAS_TRUE_OUTLINE");
            if (s_sr.flags & HAS_OUTLINE_GLYPH) != 0 { saw_icon_flag = true; }
            #[cfg(debug_assertions)]
            if let Some(plan) = k.verify_shift[s_icon]
                && plan.mode == ShiftMode::Visible
                && plan.shift_y.fract() != 0.0
                && (plan.flags & HAS_OUTLINE_GLYPH) != 0
            {
                icon_only_frac_hits += 1;
            }
            if saw_icon_flag && !checked_unshifted {
                checked_unshifted = true;
                strict.frame(1.0 / 10_000.0);
                copy.frame(1.0 / 10_000.0);
                fresh.paint.keep.or_insert().off_once = true;
                fresh.frame(1.0 / 10_000.0);
                assert_instances_byte_identical(&copy, &fresh, &format!("{label} unshifted"));
                assert!(!copy.paint.keep.or_init().has_outlines, "{label}: unshifted icon-only copy set has_outlines");
            }
            if !moving { break; }
        }
        assert!(saw_icon_flag, "scale={scale}: expected icon-only row to record HAS_OUTLINE_GLYPH");
        #[cfg(debug_assertions)]
        assert!(icon_only_frac_hits >= 3, "scale={scale}: expected >= 3 icon-only fractional shift hits, got {icon_only_frac_hits}");
    }
}

#[test]
fn sibling_dot_cycle_allows_outline_and_plain_rigid_corr_reuse_while_inner_rejects() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    use crate::{DotCycle, DotCycleDot};

    fn static_dot(key: &'static str) -> El {
        const DOTS: &[DotCycleDot] = &[DotCycleDot {
            x: 1.0,
            y: 1.0,
            size: 2.0,
            radius: 0.0,
            still: 1.0,
            cycle: None,
        }];
        el().key(key).size(8.0, 8.0).dot_cycle(DotCycle {
            view: 4.0,
            color: Color::WHITE,
            fps: 1.0,
            dots: DOTS,
            essential: false,
        })
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Reversed `paint_order` puts the high-index sibling ahead of `scroll` and the low-index
        // sibling after it so `prev_dot_cycles` stays strictly unsorted by node index.
        let list = col()
            .key("scroll")
            .absolute(0.0, 20.0)
            .size(280.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24).map(|i| match i {
                2 => el()
                    .key("plain-row")
                    .size(260.0, 28.0)
                    .fill(Color { r: 0.2, g: 0.45, b: 0.35, a: 0.85 })
                    .border(1.0, Color::WHITE.alpha(0.4)),
                3 => el()
                    .key("outline-row")
                    .size(260.0, 28.0)
                    .fill(Color { r: 0.2, g: 0.35, b: 0.55, a: 0.85 })
                    .child(
                        text("Outline glide row")
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    ),
                4 => row()
                    .key("dot-row")
                    .size(260.0, 28.0)
                    .fill(Color { r: 0.45, g: 0.25, b: 0.3, a: 0.85 })
                    .child(static_dot("inner-dot")),
                _ => el()
                    .key(format!("pad-{i}"))
                    .size(260.0, 28.0)
                    .fill(Color::WHITE.alpha(0.15)),
            }));
        el().size(300.0, 260.0)
            .child(static_dot("outer-dot-lo").absolute(4.0, 4.0).paint_order(1))
            .child(list)
            .child(static_dot("outer-dot-hi").absolute(20.0, 4.0).paint_order(-1))
    }

    for (scale, target_y) in [(1.1_f32, 15.0_f32), (1.25_f32, 10.0_f32)] {
        let [mut strict, mut copy, mut fresh] = new_windfoil_trio(view, (300.0, 260.0), scale);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|_, tx| tx.scroll_to("scroll", 0.0, target_y));
        }
        let (mut corr_transitions, mut prev_corr) = (0usize, None::<f32>);
        let (mut saw_unsorted_dots, mut saw_plain, mut saw_outline, mut saw_dot_vis) =
            (false, false, false, false);
        #[cfg(debug_assertions)]
        let (mut plain_corr_hits, mut outline_corr_hits, mut dot_corr_hits) = (0usize, 0usize, 0usize);

        for step in 1..=240 {
            strict.frame(1.0 / 120.0);
            let moving = copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            let label = format!("scoped dot-cycle scale={scale} step={step}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict PaintKeep mismatch");
            assert_instances_byte_identical(&copy, &fresh, &label);

            let s_plain = strict.tree.nodes.iter().position(|n| n.named("plain-row")).unwrap();
            let s_outline = strict.tree.nodes.iter().position(|n| n.named("outline-row")).unwrap();
            let s_dot = strict.tree.nodes.iter().position(|n| n.named("dot-row")).unwrap();
            let s_cold = strict.paint.inh_cold_of(&strict.paint.inh_scratch[s_plain]);
            let corr_changed = if s_cold.rigid_gliding[1] {
                let cy = s_cold.rigid_corr[1];
                let changed = prev_corr.is_some_and(|pc| pc != cy);
                if changed {
                    corr_transitions += 1;
                }
                prev_corr = Some(cy);
                changed
            } else {
                prev_corr = None;
                false
            };

            let k = strict.paint.keep.or_init();
            if k.prev_dot_cycles.len() == 3
                && k.prev_dot_cycles.windows(2).any(|w| w[0].node > w[1].node)
            {
                saw_unsorted_dots = true;
            }
            let pf = k.shift[s_plain].flags;
            if (pf & (SHIFT_VIS | HAS_ATLAS_GLYPH | HAS_OUTLINE_GLYPH)) == SHIFT_VIS {
                saw_plain = true;
            }
            if (k.shift[s_outline].flags & HAS_OUTLINE_GLYPH) != 0 {
                saw_outline = true;
            }
            if (k.shift[s_dot].flags & SHIFT_VIS) != 0 {
                saw_dot_vis = true;
            }

            #[cfg(debug_assertions)]
            if corr_changed {
                if let Some(plan) = k.verify_shift[s_plain]
                    && plan.mode == ShiftMode::Visible
                {
                    assert_eq!(
                        plan.flags & (HAS_ATLAS_GLYPH | HAS_OUTLINE_GLYPH),
                        0,
                        "{label}: plain-row must carry no glyph flags"
                    );
                    plain_corr_hits += 1;
                }
                if let Some(plan) = k.verify_shift[s_outline]
                    && plan.mode == ShiftMode::Visible
                    && (plan.flags & HAS_OUTLINE_GLYPH) != 0
                {
                    outline_corr_hits += 1;
                }
                if let Some(plan) = k.verify_shift[s_dot]
                    && plan.mode == ShiftMode::Visible
                {
                    dot_corr_hits += 1;
                }
            }
            #[cfg(not(debug_assertions))]
            let _ = corr_changed;

            if !moving {
                break;
            }
        }

        assert!(saw_unsorted_dots, "scale={scale}: expected 3 unsorted prev_dot_cycles entries");
        assert!(saw_plain, "scale={scale}: expected plain-row with SHIFT_VIS and no glyph flags");
        assert!(saw_outline, "scale={scale}: expected outline-row with HAS_OUTLINE_GLYPH");
        assert!(saw_dot_vis, "scale={scale}: expected dot-row with SHIFT_VIS");
        assert!(
            corr_transitions >= 2,
            "scale={scale}: expected >= 2 rigid_corr transitions, got {corr_transitions}"
        );
        #[cfg(debug_assertions)]
        {
            assert!(
                plain_corr_hits >= 2,
                "scale={scale}: expected >= 2 plain-row rigid_corr reuse hits, got {plain_corr_hits}"
            );
            assert!(
                outline_corr_hits >= 2,
                "scale={scale}: expected >= 2 outline-row rigid_corr reuse hits, got {outline_corr_hits}"
            );
            assert_eq!(
                dot_corr_hits, 0,
                "scale={scale}: dot-row containing an inner DotCycle must reject rigid_corr reuse"
            );
        }
    }
}

#[test]
fn plain_siblings_reuse_rigid_corr_without_coalescing_guarded_neighbors_or_atlas_text() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let _snap_guard = ScopedScrollPixelSnap::set(Some(false));

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(280.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24).map(|i| match i {
                1 => el()
                    .key("plain-a")
                    .size(260.0, 28.0)
                    .fill(Color { r: 0.2, g: 0.4, b: 0.5, a: 0.85 }),
                2 => el()
                    .key("plain-b")
                    .size(260.0, 28.0)
                    .fill(Color { r: 0.25, g: 0.45, b: 0.35, a: 0.85 })
                    .border(1.0, Color::WHITE.alpha(0.35)),
                3 => el().key("nested-wrap").size(260.0, 28.0).child(
                    col()
                        .key("nested-scroll")
                        .size(120.0, 20.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(el().size(120.0, 80.0).fill(Color::WHITE.alpha(0.2))),
                ),
                4 => el()
                    .key("atlas-row")
                    .size(260.0, 28.0)
                    .fill(Color { r: 0.3, g: 0.3, b: 0.5, a: 0.85 })
                    .child(
                        text("Atlas guarded row")
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    ),
                8 => el()
                    .key("clipped-edge-row")
                    .size(260.0, 28.0)
                    .clip_fade(0.0, 0.0, 0.0, 0.0)
                    .child(el().size(260.0, 28.0).fill(Color::WHITE.alpha(0.3))),
                _ => el()
                    .key(format!("pad-{i}"))
                    .size(260.0, 28.0)
                    .fill(Color::WHITE.alpha(0.15)),
            }))
    }

    for (scale, target_y) in [(1.1_f32, 15.0_f32), (1.25_f32, 10.0_f32)] {
        let mut rts = [(); 3].map(|_| Runtime::new((), view, (280.0, 220.0), Env::new(true, scale)));
        for r in &mut rts {
            r.set_system_reduced_motion(false);
            r.set_font_smoothing(FontSmoothing::WindfoilChromium);
            r.text.atlas.outlines.set_support(Support::MasksOnly);
            r.frame(0.0);
        }
        let [mut strict, mut copy, mut fresh] = rts;
        strict.set_paint_keep_strict(true);
        copy.set_paint_keep_copies(true);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|_, tx| tx.scroll_to("scroll", 0.0, target_y));
        }
        let (mut corr_transitions, mut prev_corr) = (0usize, None::<f32>);
        let (mut saw_nested, mut saw_atlas) = (false, false);
        #[cfg(debug_assertions)]
        let (mut plain_a_hits, mut plain_b_hits, mut nested_hits, mut atlas_hits) =
            (0usize, 0usize, 0usize, 0usize);

        for step in 1..=240 {
            strict.frame(1.0 / 120.0);
            let moving = copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            let label = format!("plain siblings scale={scale} step={step}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict PaintKeep mismatch");
            assert_instances_byte_identical(&copy, &fresh, &label);

            let s_a = strict.tree.nodes.iter().position(|n| n.named("plain-a")).unwrap();
            let s_b = strict.tree.nodes.iter().position(|n| n.named("plain-b")).unwrap();
            let s_nested = strict.tree.nodes.iter().position(|n| n.named("nested-wrap")).unwrap();
            let s_atlas = strict.tree.nodes.iter().position(|n| n.named("atlas-row")).unwrap();
            let s_cold = strict.paint.inh_cold_of(&strict.paint.inh_scratch[s_a]);
            let corr_changed = if s_cold.rigid_gliding[1] {
                let cy = s_cold.rigid_corr[1];
                let changed = prev_corr.is_some_and(|pc| pc != cy);
                if changed {
                    corr_transitions += 1;
                }
                prev_corr = Some(cy);
                changed
            } else {
                prev_corr = None;
                false
            };

            let k = strict.paint.keep.or_init();
            if (k.shift[s_nested].flags & HAS_NON_UNIFORM_SCROLL_CHILD) != 0 {
                saw_nested = true;
            }
            if (k.shift[s_atlas].flags & HAS_ATLAS_GLYPH) != 0 {
                saw_atlas = true;
            }

            #[cfg(debug_assertions)]
            if corr_changed {
                if k.verify_shift[s_a].is_some_and(|p| p.mode == ShiftMode::Visible) {
                    plain_a_hits += 1;
                }
                if k.verify_shift[s_b].is_some_and(|p| p.mode == ShiftMode::Visible) {
                    plain_b_hits += 1;
                }
                if k.verify_shift[s_nested].is_some_and(|p| p.mode == ShiftMode::Visible) {
                    nested_hits += 1;
                }
                if k.verify_shift[s_atlas].is_some_and(|p| p.mode == ShiftMode::Visible) {
                    atlas_hits += 1;
                }
            }
            #[cfg(not(debug_assertions))]
            let _ = (corr_changed, s_b);

            if !moving {
                break;
            }
        }

        assert!(saw_nested, "scale={scale}: expected nested-wrap with HAS_NON_UNIFORM_SCROLL_CHILD");
        assert!(saw_atlas, "scale={scale}: expected atlas-row with HAS_ATLAS_GLYPH");
        assert!(
            corr_transitions >= 2,
            "scale={scale}: expected >= 2 rigid_corr transitions, got {corr_transitions}"
        );
        #[cfg(debug_assertions)]
        {
            assert!(plain_a_hits >= 2, "scale={scale}: expected >= 2 plain-a hits, got {plain_a_hits}");
            assert!(plain_b_hits >= 2, "scale={scale}: expected >= 2 plain-b hits, got {plain_b_hits}");
            assert_eq!(nested_hits, 0, "scale={scale}: nested-wrap must reject rigid_corr reuse");
            assert_eq!(atlas_hits, 0, "scale={scale}: atlas-row must reject rigid_corr reuse");
        }
    }
}

fn assert_hover_shift_parity<S: 'static>(copy: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_instances_byte_identical(copy, fresh, label);
    assert_eq!(copy.paint.drawn.len(), fresh.paint.drawn.len(), "{label}: drawn len differs");
    for (idx, (d1, d2)) in copy.paint.drawn.iter().zip(&fresh.paint.drawn).enumerate() {
        assert_eq!(
            d1.map(f32::to_bits),
            d2.map(f32::to_bits),
            "{label}: drawn[{idx}] differs ({d1:?} vs {d2:?})",
        );
    }
    assert_eq!(copy.hit.hits.len(), fresh.hit.hits.len(), "{label}: hit len differs");
    for (idx, ((id1, r1), (id2, r2))) in copy.hit.hits.iter().zip(&fresh.hit.hits).enumerate() {
        assert_eq!(id1, id2, "{label}: hit[{idx}] id differs");
        assert_eq!(
            r1.map(f32::to_bits),
            r2.map(f32::to_bits),
            "{label}: hit[{idx}] rect differs ({r1:?} vs {r2:?})",
        );
    }
    assert_eq!(copy.paint.seen, fresh.paint.seen, "{label}: seen differs");
    assert_eq!(
        copy.paint.inh_scratch.len(),
        fresh.paint.inh_scratch.len(),
        "{label}: inh_scratch len differs",
    );
    for idx in 0..copy.paint.inh_scratch.len() {
        let g1 = copy.paint.inh_cold_of(&copy.paint.inh_scratch[idx]).group_rect;
        let g2 = fresh.paint.inh_cold_of(&fresh.paint.inh_scratch[idx]).group_rect;
        assert_eq!(
            g1.map(f32::to_bits),
            g2.map(f32::to_bits),
            "{label}: node {idx} group_rect differs ({g1:?} vs {g2:?})",
        );
    }
}

fn find_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn run_hover_coalesce_case(
    view: fn(&(), &mut Cx<()>) -> El,
    vp: (f32, f32),
    scroll: (f32, &[f32]),
    check_pair: (&str, &str),
    min_absorbed: usize,
    tag: &str,
) {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let (start_y, steps) = scroll;
    for scale in [1.0_f32, 1.5, 2.0] {
        let mut rts = [(); 3].map(|_| Runtime::new((), view, vp, Env::new(true, scale)));
        for r in &mut rts {
            r.frame(0.0);
            r.update_if(|_, tx| {
                tx.scroll_to_instant("vp", 0.0, start_y);
                false
            });
            for _ in 0..4 {
                r.frame(1.0 / 60.0);
            }
        }
        let [mut strict, mut copy, mut fresh] = rts;
        strict.set_paint_keep_strict(true);
        copy.set_paint_keep_strict(true);
        copy.set_paint_keep_copies(true);

        let idx_a = find_key(&copy, check_pair.0);
        let idx_b = find_key(&copy, check_pair.1);
        assert_ne!(
            copy.paint.inh_scratch[idx_a].cold,
            copy.paint.inh_scratch[idx_b].cold,
            "{tag} scale={scale}: expected distinct InhCold indices for {check_pair:?}",
        );
        let mut prev_gr_a = copy.paint.inh_cold_of(&copy.paint.inh_scratch[idx_a]).group_rect;
        let mut prev_y = start_y;

        for (step, &target_y) in steps.iter().enumerate() {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update_if(|_, tx| {
                    tx.scroll_to_instant("vp", 0.0, target_y);
                    false
                });
            }
            strict.frame(1.0 / 60.0);
            reset_shifted_sibling_bulk_copy_stats();
            copy.frame(1.0 / 60.0);
            let (bulk_copies, absorbed) = shifted_sibling_bulk_copy_stats();
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);

            let label = format!("{tag} scale={scale} step={step} y={target_y}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict mismatch");
            assert_eq!(copy.paint_keep_mismatches(), 0, "{label}: copy mismatch");
            assert_hover_shift_parity(&copy, &fresh, &label);
            assert!(
                bulk_copies >= 1 && absorbed >= min_absorbed && absorbed > bulk_copies,
                "{label}: expected >= {min_absorbed} coalesced siblings, got bulk_copies={bulk_copies} absorbed={absorbed}",
            );

            let cur_gr_a = copy.paint.inh_cold_of(&copy.paint.inh_scratch[idx_a]).group_rect;
            let ddy = prev_y - target_y;
            assert_eq!(
                cur_gr_a[1].to_bits(),
                (prev_gr_a[1] + ddy).to_bits(),
                "{label}: {} group_rect top did not shift by {ddy}",
                check_pair.0,
            );
            assert_eq!(
                cur_gr_a[3].to_bits(),
                (prev_gr_a[3] + ddy).to_bits(),
                "{label}: {} group_rect bottom did not shift by {ddy}",
                check_pair.0,
            );
            prev_gr_a = cur_gr_a;
            prev_y = target_y;
        }

        let hit_y = (prev_gr_a[1] + prev_gr_a[3]) * 0.5;
        if hit_y > 16.0 && hit_y < vp.1 - 16.0 {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.pointer_move(vp.0 * 0.5, hit_y);
            }
            strict.frame(1.0 / 60.0);
            copy.frame(1.0 / 60.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);
            let label = format!("{tag} scale={scale} post-scroll hover");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict mismatch");
            assert_hover_shift_parity(&copy, &fresh, &label);
        }
    }
}

#[test]
fn shift_cold_compatible_allows_hover_and_snap_parent_and_rejects_shift_fields() {
    let base = InhCold {
        in_scroll: true,
        group_rect: [0.0, 0.0, 320.0, 32.0],
        ..InhCold::DEFAULT
    };
    assert!(siblings::shift_cold_compatible(&base, &base));
    assert!(siblings::shift_cold_compatible(
        &base,
        &InhCold { group_rect: [0.0, 32.0, 320.0, 64.0], ..base },
    ));

    let rest_a = Rest { exact: [0.0, 0.0, 320.0, 32.0], at: [0.0, 0.0, 320.0, 32.0] };
    let rest_b = Rest { exact: [0.0, 32.0, 320.0, 64.0], at: [0.0, 32.0, 320.0, 64.0] };
    let snap_a = InhCold {
        snap_parent: Some(Parent { rest: rest_a, now: rest_a, left: [0.0; 4] }),
        ..base
    };
    let snap_b = InhCold {
        group_rect: [0.0, 32.0, 320.0, 64.0],
        snap_parent: Some(Parent { rest: rest_b, now: rest_b, left: [0.0; 4] }),
        ..base
    };
    assert!(siblings::shift_cold_compatible(&snap_a, &snap_b));

    let table = [InhCold { group_rect: [0.0, 32.0, 200.0, 64.0], ..InhCold::DEFAULT }];
    assert!(siblings::shift_cold_indices_compatible(&table, 0, 1));
    assert!(siblings::shift_cold_indices_compatible(&table, 1, 0));
    assert!(!siblings::shift_cold_indices_compatible(&table, 0, 2));
    assert!(!siblings::shift_cold_indices_compatible(&table, 2, 0));

    let rejected: &[(&str, InhCold)] = &[
        ("rigid_gliding", InhCold { rigid_gliding: [false, true], ..base }),
        ("rigid_corr_x", InhCold { rigid_corr: [0.25, 0.0], ..base }),
        ("rigid_corr_y", InhCold { rigid_corr: [0.0, 0.25], ..base }),
        ("rigid_corr_neg_zero", InhCold { rigid_corr: [0.0, -0.0], ..base }),
        ("scroll_dy_err", InhCold { scroll_dy_err: 1e-6, ..base }),
        ("scroll_dy_err_neg_zero", InhCold { scroll_dy_err: -0.0, ..base }),
        ("scroll_rigid_err", InhCold { scroll_rigid_err: -1e-6, ..base }),
        ("snap_phase", InhCold { snap_phase: 0.125, ..base }),
        ("snap_phase_neg_zero", InhCold { snap_phase: -0.0, ..base }),
        ("snap_phase_err", InhCold { snap_phase_err: 1e-5, ..base }),
        ("snap_phase_exact", InhCold { snap_phase_exact: 1e-5, ..base }),
        ("snap_shift_int", InhCold { snap_shift_int: 1, ..base }),
        ("snap_layer", InhCold { snap_layer: 1, ..base }),
        ("in_scroll", InhCold { in_scroll: false, ..base }),
        ("group_hidden", InhCold { group_hidden: true, ..base }),
        ("first_fade", InhCold { first_fade: 0.5, ..base }),
        ("growth_bottom", InhCold { growth_bottom: Some(240.0), ..base }),
        ("fade", InhCold { fade: [0.0, 12.0, 0.0, 0.0], ..base }),
        ("paint_fade", InhCold { paint_fade: [0.0, 0.0, 0.0, 12.0], ..base }),
        ("fade_origin", InhCold { fade_origin: [0.0, 0.0, 320.0, 200.0], ..base }),
        ("paint_fade_origin", InhCold { paint_fade_origin: [0.0, 12.0, 320.0, 200.0], ..base }),
        ("snap_steady", InhCold { snap_steady: [4.0, 0.0], ..base }),
        ("snap_contain", InhCold { snap_contain: [4.0, 0.0], ..base }),
    ];
    for (label, diff) in rejected {
        assert!(!siblings::shift_cold_compatible(&base, diff), "{label} must reject coalescing");
        assert!(!siblings::shift_cold_compatible(diff, &base), "{label} must reject symmetrically");
    }
}

#[test]
fn hover_siblings_coalesce_in_plain_sticky_and_mixed_lists() {
    fn hover_row(i: usize) -> El {
        col()
            .key(format!("row-{i}"))
            .w_full()
            .h(32.0)
            .hover(Color::WHITE.alpha(0.08))
            .on_press(|_: &mut ()| {})
            .child(
                text(format!("Row {i}: amber lantern"))
                    .font(TextStyle::new(14.0, 400.0))
                    .color(Color::WHITE),
            )
    }

    fn plain_view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().fill(Color::BLACK).child(
            col()
                .key("vp")
                .size(360.0, 480.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .clip_fade(0.0, 12.0, 0.0, 12.0)
                .child(col().w_full().children((0..40).map(hover_row))),
        )
    }

    fn sticky_view(_: &(), _: &mut Cx<()>) -> El {
        let sections = (0..6).map(|section| {
            col()
                .key(format!("section-{section}"))
                .w_full()
                .child(
                    text(format!("Section {section}"))
                        .key(format!("header-{section}"))
                        .h(32.0)
                        .w_full()
                        .fill(Color::BLACK)
                        .color(Color::WHITE)
                        .sticky_top(0.0),
                )
                .children((0..16).map(move |i| hover_row(section * 16 + i)))
        });
        col().w_full().h_full().fill(Color::BLACK).child(
            col()
                .key("vp")
                .size(360.0, 480.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .clip_fade(0.0, 12.0, 0.0, 12.0)
                .child(col().w_full().children(sections)),
        )
    }

    fn mixed_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..40).map(|i| match i % 3 {
            0 => col().key(format!("row-{i}")).w_full().h(32.0).child(
                text(format!("Plain {i}")).font(TextStyle::new(14.0, 400.0)).color(Color::WHITE),
            ),
            1 => hover_row(i),
            _ => col().key(format!("row-{i}")).w_full().h(32.0).hover_group().child(
                text(format!("Group {i}")).font(TextStyle::new(14.0, 400.0)).color(Color::WHITE),
            ),
        });
        col().w_full().h_full().fill(Color::BLACK).child(
            col()
                .key("vp")
                .size(360.0, 480.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .clip_fade(0.0, 12.0, 0.0, 12.0)
                .child(col().w_full().children(rows)),
        )
    }

    run_hover_coalesce_case(
        plain_view,
        (360.0, 480.0),
        (192.0, &[200.0, 208.0, 200.0]),
        ("row-10", "row-11"),
        24,
        "plain-hover",
    );
    run_hover_coalesce_case(
        sticky_view,
        (360.0, 480.0),
        (192.0, &[200.0, 208.0, 200.0]),
        ("row-10", "row-11"),
        40,
        "sticky-hover",
    );
    run_hover_coalesce_case(
        mixed_view,
        (360.0, 480.0),
        (192.0, &[200.0, 208.0]),
        ("row-10", "row-9"),
        20,
        "mixed-hover",
    );
}

#[test]
fn hover_siblings_do_not_coalesce_across_clip_fade_sibling() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..40).map(|i| {
            let base = col()
                .key(format!("row-{i}"))
                .w_full()
                .h(32.0)
                .hover(Color::WHITE.alpha(0.08))
                .on_press(|_: &mut ()| {})
                .child(
                    text(format!("Row {i}"))
                        .font(TextStyle::new(14.0, 400.0))
                        .color(Color::WHITE),
                );
            if i == 12 { base.clip_fade(0.0, 8.0, 0.0, 8.0) } else { base }
        });
        col().w_full().h_full().fill(Color::BLACK).child(
            col()
                .key("vp")
                .size(360.0, 480.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(col().w_full().children(rows)),
        )
    }

    let mut rts = [(); 3].map(|_| Runtime::new((), view, (360.0, 480.0), Env::new(true, 1.0)));
    for r in &mut rts {
        r.frame(0.0);
        r.update_if(|_, tx| {
            tx.scroll_to_instant("vp", 0.0, 192.0);
            false
        });
        for _ in 0..4 {
            r.frame(1.0 / 60.0);
        }
    }
    let [mut strict, mut copy, mut fresh] = rts;
    strict.set_paint_keep_strict(true);
    copy.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);

    let r11 = find_key(&copy, "row-11");
    let r12 = find_key(&copy, "row-12");
    let c11 = copy.paint.inh_cold_of(&copy.paint.inh_scratch[r11]);
    let c12 = copy.paint.inh_cold_of(&copy.paint.inh_scratch[r12]);
    assert!(!siblings::shift_cold_compatible(c11, c12), "clip_fade row must reject compatibility");

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update_if(|_, tx| {
            tx.scroll_to_instant("vp", 0.0, 200.0);
            false
        });
    }
    strict.frame(1.0 / 60.0);
    reset_shifted_sibling_bulk_copy_stats();
    copy.frame(1.0 / 60.0);
    let (bulk_copies, absorbed) = shifted_sibling_bulk_copy_stats();
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);

    assert_eq!(strict.paint_keep_mismatches(), 0);
    assert_hover_shift_parity(&copy, &fresh, "clip-fade split");
    assert!(bulk_copies >= 3, "expected visible run split around clip_fade row, got {bulk_copies}");
    assert!(absorbed >= 20 && absorbed <= 38, "unexpected absorbed count {absorbed}");
}
