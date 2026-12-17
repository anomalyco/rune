//! Unit and bit-exact parity tests for `shift::plan` under constant 1/64-quantized `rigid_corr`
//! and high-velocity fallback `WheelEase` snapping.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::el::{GrowthSpec, ScrollSpec};
use crate::render::{Instance, KIND_GLYPH, KIND_RECT};
use crate::text::outline::Support;
use crate::{
    Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, WheelCurve, WheelEvent, col, el, text,
};

use super::{HAS_ATLAS_GLYPH, HAS_OUTLINE_GLYPH, InhCold, ShiftMode, rigid_corr_shift_safe};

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
fn fallback_wheel_ease_snap_and_tail_transitions_keep_bit_exact_paint_keep_parity() {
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