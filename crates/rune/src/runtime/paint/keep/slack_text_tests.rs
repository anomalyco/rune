//! Strict parity and fail-closed tests for stationary slack-width text leaf reuse on resize.

use super::*;
use crate::Direction;
use crate::render::Instance;
use crate::text::outline::Support;
use crate::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, row, text};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn make_triple<S: Clone + 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    vp: (f32, f32),
    scale: f32,
) -> [Runtime<S>; 3] {
    let mut rts = [(); 3].map(|_| Runtime::new(state.clone(), view, vp, Env::new(true, scale)));
    for r in &mut rts {
        r.set_system_reduced_motion(false);
        r.set_font_smoothing(FontSmoothing::WindfoilChromium);
        r.text.atlas.outlines.set_support(Support::Drawn);
        r.set_outline_gliding(false);
        r.frame(0.0);
    }
    rts[0].set_paint_keep_strict(true);
    rts[1].set_paint_keep_copies(true);
    rts
}

fn resize_triple<S: 'static>(rts: &mut [Runtime<S>; 3], width: f32, height: f32, scale: f32) {
    for r in rts.iter_mut() {
        r.set_viewport((width, height), scale);
    }
    rts[0].frame(1.0 / 60.0);
    rts[1].frame(1.0 / 60.0);
    rts[2].paint.keep.off_once = true;
    rts[2].frame(1.0 / 60.0);
}

fn assert_parity<S: 'static>(rts: &[Runtime<S>; 3], label: &str) {
    let [strict, copied, fresh] = rts;
    assert_eq!(
        strict.paint.keep.check_mismatches, 0,
        "{label}: check_mismatches"
    );
    assert_eq!(
        strict.paint.keep.verify_mismatches, 0,
        "{label}: verify_mismatches"
    );
    let a = bytemuck::cast_slice::<Instance, u8>(&copied.instances);
    let b = bytemuck::cast_slice::<Instance, u8>(&fresh.instances);
    assert_eq!(
        copied.instances.len(),
        fresh.instances.len(),
        "{label}: instance count differs"
    );
    assert_eq!(
        a, b,
        "{label}: copied instances are not byte-identical to fresh"
    );
    assert_eq!(
        copied.paint.drawn.len(),
        fresh.paint.drawn.len(),
        "{label}: drawn len"
    );
    for (idx, (d1, d2)) in copied
        .paint
        .drawn
        .iter()
        .zip(&fresh.paint.drawn)
        .enumerate()
    {
        assert_eq!(
            d1.map(f32::to_bits),
            d2.map(f32::to_bits),
            "{label}: drawn[{idx}] differs: {d1:?} vs {d2:?}"
        );
    }
    assert_eq!(copied.paint.seen, fresh.paint.seen, "{label}: seen differs");
}

#[test]
fn stationary_slack_width_text_leaf_reuses_across_pow2_and_fractional_scales() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().key("list").w_full().gap(4.0);
        for i in 0..8 {
            let title = text(format!("Item {i:03} - quiet harbor lantern"))
                .key(format!("title-{i}"))
                .font(TextStyle::new(13.0, 500.0))
                .color(Color::WHITE)
                .grow(1.0)
                .shrink()
                .truncate();
            let meta = text(format!("slot-{i}"))
                .key(format!("meta-{i}"))
                .font(TextStyle::new(12.0, 400.0))
                .color(Color::WHITE.alpha(0.65));
            list = list.child(
                row()
                    .key(format!("row-{i}"))
                    .w_full()
                    .h(32.0)
                    .px(36.0)
                    .gap(10.0)
                    .center_y()
                    .fill(rgb(0.12, 0.14, 0.18))
                    .child(title)
                    .child(meta),
            );
        }
        col().key("root").w_full().h_full().clip_x().child(list)
    }

    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let mut rts = make_triple((), view, (640.0, 360.0), scale);
        for (step, width) in [800.0f32, 640.0, 920.0, 720.0, 640.0]
            .into_iter()
            .enumerate()
        {
            resize_triple(&mut rts, width, 360.0, scale);
            assert_parity(
                &rts,
                &format!("slack-text scale={scale} step={step} w={width}"),
            );
            assert_eq!(
                rts[0].paint.keep.last_slack_text_hits, 8,
                "scale={scale} step={step}: all 8 stationary slack-width text leaves must verify-reuse",
            );
            assert_eq!(
                rts[1].paint.keep.last_slack_text_hits, 8,
                "scale={scale} step={step}: all 8 stationary slack-width text leaves must copy-reuse",
            );
        }
    }
}

#[test]
fn slack_width_text_leaf_fails_closed_for_rtl_and_truncate_fade() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rtl_dir = text("Hello RTL container")
            .key("rtl-dir")
            .font(TextStyle::new(13.0, 400.0))
            .color(Color::WHITE)
            .dir(Direction::Rtl)
            .grow(1.0)
            .shrink()
            .truncate();
        let rtl_script = text("مرحبا بالعالم")
            .key("rtl-script")
            .font(TextStyle::new(13.0, 400.0))
            .color(Color::WHITE)
            .grow(1.0)
            .shrink()
            .truncate();
        let fade_trunc = text("Fade truncated label")
            .key("fade-trunc")
            .font(TextStyle::new(13.0, 400.0))
            .color(Color::WHITE)
            .grow(1.0)
            .shrink()
            .truncate_fade();
        col()
            .key("root")
            .w_full()
            .h_full()
            .gap(6.0)
            .child(row().w_full().h(28.0).px(8.0).child(rtl_dir))
            .child(row().w_full().h(28.0).px(8.0).child(rtl_script))
            .child(row().w_full().h(28.0).px(8.0).child(fade_trunc))
    }

    for scale in [1.0f32, 1.5, 2.0] {
        let mut rts = make_triple((), view, (520.0, 200.0), scale);
        for (step, width) in [680.0f32, 480.0, 720.0].into_iter().enumerate() {
            resize_triple(&mut rts, width, 200.0, scale);
            assert_parity(
                &rts,
                &format!("fail-closed scale={scale} step={step} w={width}"),
            );
            assert_eq!(
                rts[0].paint.keep.last_slack_text_hits, 0,
                "scale={scale} step={step}: RTL and truncate_fade leaves must fail closed on verify",
            );
            assert_eq!(
                rts[1].paint.keep.last_slack_text_hits, 0,
                "scale={scale} step={step}: RTL and truncate_fade leaves must fail closed on copy",
            );
        }
    }
}

#[test]
fn slack_width_text_leaf_elided_transitions_fail_closed_and_resume_reuse() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let title =
            text("A moderately long title that elides when the window narrows below 220 pt")
                .key("title")
                .font(TextStyle::new(13.0, 500.0))
                .color(Color::WHITE)
                .grow(1.0)
                .shrink()
                .truncate();
        col()
            .key("root")
            .w_full()
            .h_full()
            .clip_x()
            .child(row().w_full().h(32.0).px(36.0).child(title))
    }

    for scale in [1.0f32, 1.25, 2.0] {
        // Start wide (un-elided) -> narrow (elided) -> narrow2 (still elided) -> wide (elided -> un-elided)
        // -> wider (un-elided -> un-elided: must reuse!) -> narrow (un-elided -> elided: must fail closed).
        let mut rts = make_triple((), view, (760.0, 120.0), scale);
        let t_idx = node_idx(&rts[0], "title");
        assert!(
            rts[0].tree.nodes[t_idx].elided.is_none(),
            "initial wide frame must be un-elided"
        );

        let steps = [
            (160.0f32, true, false, "wide->narrow-elided"),
            (140.0, true, false, "narrow-elided->narrower-elided"),
            (740.0, false, false, "elided->wide-unelided"),
            (860.0, false, true, "unelided->wider-unelided"),
            (720.0, false, true, "wider-unelided->wide-unelided"),
            (150.0, true, false, "unelided->narrow-elided"),
        ];
        for (width, expect_elided, expect_slack_reuse, tag) in steps {
            resize_triple(&mut rts, width, 120.0, scale);
            assert_parity(&rts, &format!("elide-transition scale={scale} {tag}"));
            let idx = node_idx(&rts[0], "title");
            assert_eq!(
                rts[0].tree.nodes[idx].elided.is_some(),
                expect_elided,
                "scale={scale} {tag}: unexpected elision state"
            );
            let expected_hits = usize::from(expect_slack_reuse);
            assert_eq!(
                rts[0].paint.keep.last_slack_text_hits, expected_hits,
                "scale={scale} {tag}: strict slack reuse mismatch"
            );
            assert_eq!(
                rts[1].paint.keep.last_slack_text_hits, expected_hits,
                "scale={scale} {tag}: copy slack reuse mismatch"
            );
        }
    }
}

#[test]
fn slack_width_text_leaf_reuses_with_tight_px8_padding_on_resize() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let title = text("Short title")
            .key("tight-title")
            .font(TextStyle::new(13.0, 500.0))
            .color(Color::WHITE)
            .grow(1.0)
            .shrink()
            .truncate();
        col()
            .key("root")
            .w_full()
            .h_full()
            .clip_x()
            .child(row().w_full().h(28.0).px(8.0).center_y().child(title))
    }

    for scale in [1.0f32, 1.5, 2.0] {
        let mut rts = make_triple((), view, (480.0, 100.0), scale);
        for (step, width) in [640.0f32, 420.0, 560.0].into_iter().enumerate() {
            resize_triple(&mut rts, width, 100.0, scale);
            assert_parity(
                &rts,
                &format!("tight-px8 scale={scale} step={step} w={width}"),
            );
            assert_eq!(
                rts[0].paint.keep.last_slack_text_hits, 1,
                "scale={scale} step={step}: tight .px(8.0) slack-width text leaf must verify-reuse",
            );
            assert_eq!(
                rts[1].paint.keep.last_slack_text_hits, 1,
                "scale={scale} step={step}: tight .px(8.0) slack-width text leaf must copy-reuse",
            );
        }
    }
}

#[test]
fn slack_width_text_leaf_nonzero_left_inset_fails_closed_across_clip_widening() {
    #[derive(Clone)]
    struct ClipState {
        clip_w: f32,
        box_w: f32,
    }

    fn view(s: &ClipState, _: &mut Cx<ClipState>) -> El {
        let leaf = text("Inset clip")
            .key("inset-leaf")
            .font(TextStyle::new(13.0, 500.0))
            .color(Color::WHITE)
            .grow(1.0)
            .shrink()
            .truncate()
            .pl(160.0)
            .py(4.0);
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(
                col()
                    .key("clipper")
                    .w(s.clip_w)
                    .h(28.0)
                    .clip_x()
                    .child(row().key("inner").w(s.box_w).h(28.0).child(leaf)),
            )
    }

    for scale in [1.0f32, 1.5, 2.0] {
        // Start with the outer clip cutting through the leaf's glyphs (160pt left inset +
        // text width > 190pt clip) while the leaf's own box is wide enough not to elide.
        let mut rts = make_triple(
            ClipState { clip_w: 190.0, box_w: 360.0 },
            view,
            (640.0, 100.0),
            scale,
        );

        // 1. Widen both the clip and the leaf's trailing slack: glyphs past x=190 become newly
        //    visible, so slack-text reuse MUST fail closed (0 hits) and match fresh paint.
        for r in &mut rts {
            r.update(|st, tx| {
                tx.instant();
                st.clip_w = 400.0;
                st.box_w = 400.0;
            });
        }
        rts[0].frame(1.0 / 60.0);
        rts[1].frame(1.0 / 60.0);
        rts[2].paint.keep.off_once = true;
        rts[2].frame(1.0 / 60.0);
        assert_parity(&rts, &format!("inset-clip-widen scale={scale}"));
        assert_eq!(
            rts[0].paint.keep.last_slack_text_hits, 0,
            "scale={scale}: widening clip over inset text must fail closed on verify",
        );
        assert_eq!(
            rts[1].paint.keep.last_slack_text_hits, 0,
            "scale={scale}: widening clip over inset text must fail closed on copy",
        );

        // 2. Once fully clear of the clip, further slack-width growth MUST resume reuse.
        for r in &mut rts {
            r.update(|st, tx| {
                tx.instant();
                st.clip_w = 520.0;
                st.box_w = 500.0;
            });
        }
        rts[0].frame(1.0 / 60.0);
        rts[1].frame(1.0 / 60.0);
        rts[2].paint.keep.off_once = true;
        rts[2].frame(1.0 / 60.0);
        assert_parity(&rts, &format!("inset-clear-reuse scale={scale}"));
        assert_eq!(
            rts[0].paint.keep.last_slack_text_hits, 1,
            "scale={scale}: fully clear inset text must resume slack-text verify-reuse",
        );
        assert_eq!(
            rts[1].paint.keep.last_slack_text_hits, 1,
            "scale={scale}: fully clear inset text must resume slack-text copy-reuse",
        );
    }
}
