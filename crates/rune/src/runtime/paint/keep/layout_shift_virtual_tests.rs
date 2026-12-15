//! Focused regression tests for cross-binade horizontal spring glide `KIND_RECT` width invariance
//! and `2.0x` right-aligned `.px(10.0)` virtual badge `ShiftRec::bounds` clearance.

use std::borrow::Cow;

use super::layout_shift_tests::{assert_triple_parity, make_triple, rgb, step_triple};
use crate::render::KIND_RECT;
use crate::{Color, Cx, El, GrowthSpec, ScrollSpec, Spring, TextStyle, col, el, row, text};

#[test]
fn cross_binade_640pt_spring_glide_kind_rect_width_invariant_1_5x() {
    #[derive(Clone)]
    struct GlideState {
        shift_x: f32,
    }

    fn view(s: &GlideState, _: &mut Cx<GlideState>) -> El {
        let card = el()
            .key("card-640")
            .w(640.0)
            .h(80.0)
            .radius(8.0)
            .fill(rgb(0.16, 0.19, 0.24));
        row()
            .w(1200.0)
            .h(240.0)
            .fill(rgb(0.08, 0.09, 0.11))
            .child(
                el().key("pad")
                    .w(s.shift_x)
                    .h(240.0)
                    .motion(Spring::new(0.42, 0.0)),
            )
            .child(
                col()
                    .key("pane")
                    .w(680.0)
                    .h(240.0)
                    .px(20.0)
                    .py(20.0)
                    .motion(Spring::new(0.42, 0.0))
                    .fill(rgb(0.10, 0.11, 0.14))
                    .child(card),
            )
    }

    let mut rts = make_triple(GlideState { shift_x: 0.0 }, view, (1200.0, 240.0), 1.5, true);
    for r in &mut rts {
        r.update(|s, _| s.shift_x = 240.0);
    }

    let expected_w_bits = 960.0_f32.to_bits();
    for step in 1..=62 {
        step_triple(&mut rts, 1.0 / 60.0);
        let label = format!("cross-binade-640pt-1.5x step={step}");
        assert_triple_parity(&rts, &label);
        let mut found = 0usize;
        for q in &rts[1].instances {
            if q.params[1] == KIND_RECT && (q.rect[3] - 120.0).abs() < 1e-3 {
                assert_eq!(
                    q.rect[2].to_bits(),
                    expected_w_bits,
                    "{label}: KIND_RECT width wobbled mid-glide: got {} (expected 960.0)",
                    q.rect[2],
                );
                found += 1;
            }
        }
        assert_eq!(found, 1, "{label}: expected exactly one 640pt card KIND_RECT");
    }
    assert!(
        rts[1].paint.keep.stats.shifted_hits > 0,
        "1.5x cross-binade 640pt spring glide must reuse via LayoutShift",
    );
}

#[test]
fn right_aligned_px10_virtual_badge_shift_rec_bounds_clearance_2x() {
    #[derive(Clone)]
    struct VirtBadgeState {
        items: Vec<String>,
    }

    fn view(s: &VirtBadgeState, _: &mut Cx<VirtBadgeState>) -> El {
        let list = col()
            .key("vlist")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.items.len(),
                36.0,
                |s: &VirtBadgeState, i| Cow::Borrowed(s.items[i].as_str()),
                |s: &VirtBadgeState, i| {
                    let badge = text(format!("b-{i}"))
                        .key(format!("badge-{i:03}"))
                        .font(TextStyle::new(12.0, 500.0))
                        .color(Color::WHITE);
                    row()
                        .w_full()
                        .h(36.0)
                        .px(10.0)
                        .center_y()
                        .justify_between()
                        .fill(rgb(0.10, 0.12, 0.16))
                        .child(
                            text(s.items[i].as_str())
                                .font(TextStyle::new(13.0, 400.0))
                                .color(Color::WHITE),
                        )
                        .child(badge)
                },
            );
        col().w_full().h_full().fill(rgb(0.05, 0.06, 0.08)).child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let items: Vec<String> = (0..40).map(|i| format!("vrow-{i:03}")).collect();
    let mut rts = make_triple(VirtBadgeState { items }, view, (960.0, 320.0), 2.0, false);
    for _ in 0..30 {
        if !step_triple(&mut rts, 1.0 / 60.0) {
            break;
        }
    }
    assert_triple_parity(&rts, "virt-badge-initial-settled");

    let badge_idx = rts[1]
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("badge-000"))
        .expect("missing badge-000");
    let sr = rts[1].paint.keep.shift[badge_idx];
    let safe_right = 960.0 * 2.0 - 3.0;
    assert!(
        sr.bounds[2] < safe_right,
        "2.0x right-aligned .px(10.0) badge ShiftRec::bounds[2] ({}) must clear safe right edge ({safe_right})",
        sr.bounds[2],
    );

    let hits_before = rts[1].paint.keep.stats.shifted_hits;
    for (step, w) in [(0, 1280.0), (1, 960.0)] {
        for r in &mut rts {
            r.set_viewport((w, 320.0), 2.0);
        }
        step_triple(&mut rts, 1.0 / 60.0);
        assert_triple_parity(&rts, &format!("virt-badge-resize step={step} w={w}"));
    }
    assert!(
        rts[1].paint.keep.stats.shifted_hits > hits_before,
        "2.0x .px(10.0) right-aligned virtual badges must reuse via LayoutShift on horizontal resize",
    );
}
