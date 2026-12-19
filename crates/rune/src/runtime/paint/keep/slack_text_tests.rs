//! Strict parity and fail-closed tests for stationary slack-width text leaf reuse on resize.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::Direction;
use crate::render::Instance;
use crate::text::outline::Support;
use crate::{
    Color, Cx, El, Env, FontSmoothing, Gradient, Runtime, ScrollSpec, TextStyle, col, el, row, text,
};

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
    rts[2].paint.keep.or_insert().off_once = true;
    rts[2].frame(1.0 / 60.0);
}

fn assert_parity<S: 'static>(rts: &[Runtime<S>; 3], label: &str) {
    let [strict, copied, fresh] = rts;
    assert_eq!(
        strict.paint.keep.or_init().check_mismatches, 0,
        "{label}: check_mismatches"
    );
    assert_eq!(
        strict.paint.keep.or_init().verify_mismatches, 0,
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
                rts[0].paint.keep.or_init().last_slack_text_hits, 8,
                "scale={scale} step={step}: all 8 stationary slack-width text leaves must verify-reuse",
            );
            assert_eq!(
                rts[1].paint.keep.or_init().last_slack_text_hits, 8,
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
        let grad_text = text("Gradient label")
            .key("grad-text")
            .font(TextStyle::new(13.0, 400.0))
            .color(Color::WHITE)
            .text_gradient(Gradient::horizontal(Color::WHITE, rgb(0.4, 0.7, 1.0)))
            .grow(1.0)
            .shrink()
            .truncate();
        col()
            .key("root")
            .w_full()
            .h_full()
            .gap(6.0)
            .child(row().w_full().h(28.0).px(8.0).child(rtl_dir))
            .child(row().w_full().h(28.0).px(8.0).child(rtl_script))
            .child(row().w_full().h(28.0).px(8.0).child(fade_trunc))
            .child(row().w_full().h(28.0).px(8.0).child(grad_text))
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
                rts[0].paint.keep.or_init().last_slack_text_hits, 0,
                "scale={scale} step={step}: RTL and truncate_fade leaves must fail closed on verify",
            );
            assert_eq!(
                rts[1].paint.keep.or_init().last_slack_text_hits, 0,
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
                rts[0].paint.keep.or_init().last_slack_text_hits, expected_hits,
                "scale={scale} {tag}: strict slack reuse mismatch"
            );
            assert_eq!(
                rts[1].paint.keep.or_init().last_slack_text_hits, expected_hits,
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
                rts[0].paint.keep.or_init().last_slack_text_hits, 1,
                "scale={scale} step={step}: tight .px(8.0) slack-width text leaf must verify-reuse",
            );
            assert_eq!(
                rts[1].paint.keep.or_init().last_slack_text_hits, 1,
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
        rts[2].paint.keep.or_insert().off_once = true;
        rts[2].frame(1.0 / 60.0);
        assert_parity(&rts, &format!("inset-clip-widen scale={scale}"));
        assert_eq!(
            rts[0].paint.keep.or_init().last_slack_text_hits, 0,
            "scale={scale}: widening clip over inset text must fail closed on verify",
        );
        assert_eq!(
            rts[1].paint.keep.or_init().last_slack_text_hits, 0,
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
        rts[2].paint.keep.or_insert().off_once = true;
        rts[2].frame(1.0 / 60.0);
        assert_parity(&rts, &format!("inset-clear-reuse scale={scale}"));
        assert_eq!(
            rts[0].paint.keep.or_init().last_slack_text_hits, 1,
            "scale={scale}: fully clear inset text must resume slack-text verify-reuse",
        );
        assert_eq!(
            rts[1].paint.keep.or_init().last_slack_text_hits, 1,
            "scale={scale}: fully clear inset text must resume slack-text copy-reuse",
        );
    }
}

fn assert_shift_rec_parity<S: 'static>(rts: &[Runtime<S>; 3], keys: &[&str], label: &str) {
    let [_, copied, fresh] = rts;
    for &key in keys {
        let idx = node_idx(copied, key);
        assert_eq!(idx, node_idx(fresh, key), "{label}: node idx for {key}");
        let (s1, s2) = (copied.paint.keep.or_init().shift[idx], fresh.paint.keep.or_init().shift[idx]);
        assert_eq!(
            s1.bounds.map(f32::to_bits),
            s2.bounds.map(f32::to_bits),
            "{label}: shift[{key}].bounds differs: {:?} vs {:?}",
            s1.bounds,
            s2.bounds,
        );
        assert_eq!(
            s1.cull.map(f32::to_bits),
            s2.cull.map(f32::to_bits),
            "{label}: shift[{key}].cull differs: {:?} vs {:?}",
            s1.cull,
            s2.cull,
        );
        assert_eq!(s1.flags, s2.flags, "{label}: shift[{key}].flags differs");
        assert_eq!(
            s1.contain, s2.contain,
            "{label}: shift[{key}].contain differs",
        );
    }
}

fn step_triple<S: 'static>(rts: &mut [Runtime<S>; 3]) {
    rts[0].frame(1.0 / 60.0);
    rts[1].frame(1.0 / 60.0);
    rts[2].paint.keep.or_insert().off_once = true;
    rts[2].frame(1.0 / 60.0);
}

#[test]
fn slack_width_text_leaf_fractional_pad_and_y_192_case_sweep() {
    #[derive(Clone, Copy)]
    struct SweepCfg {
        pad: f32,
        y: f32,
        truncate: bool,
    }

    fn view(cfg: &SweepCfg, _: &mut Cx<SweepCfg>) -> El {
        let mut list = col().key("list").w_full().pt(cfg.y).gap(4.0);
        for i in 0..4 {
            let mut title = text(format!("Row {i} harbor lantern"))
                .key(format!("leaf-{i}"))
                .font(TextStyle::new(13.0, 500.0))
                .color(Color::WHITE)
                .grow(1.0)
                .shrink();
            if cfg.truncate {
                title = title.truncate();
            }
            list = list.child(
                row()
                    .key(format!("row-{i}"))
                    .w_full()
                    .h(32.0)
                    .px(cfg.pad)
                    .center_y()
                    .fill(rgb(0.12, 0.14, 0.18))
                    .child(title),
            );
        }
        col().key("root").w_full().h_full().clip_x().child(list)
    }

    let keys = ["leaf-0", "leaf-1", "leaf-2", "leaf-3"];
    let mut cases = 0usize;
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        for pad in [36.0f32, 36.1, 36.2, 36.3, 36.4, 36.5, 36.6, 36.7] {
            for y in [0.0f32, 0.2, 0.4] {
                for truncate in [false, true] {
                    cases += 1;
                    let cfg = SweepCfg { pad, y, truncate };
                    let mut rts = make_triple(cfg, view, (640.0, 360.0), scale);
                    for (step, width) in [(1, 800.0f32), (2, 640.0)] {
                        resize_triple(&mut rts, width, 360.0, scale);
                        let label = format!(
                            "sweep scale={scale} pad={pad} y={y} trunc={truncate} step={step} w={width}"
                        );
                        assert_parity(&rts, &label);
                        assert_shift_rec_parity(&rts, &keys, &label);
                        assert_eq!(
                            rts[0].paint.keep.or_init().last_slack_text_hits, 4,
                            "{label}: strict slack hits",
                        );
                        assert_eq!(
                            rts[1].paint.keep.or_init().last_slack_text_hits, 4,
                            "{label}: copy slack hits",
                        );
                    }
                }
            }
        }
    }
    assert_eq!(cases, 192);
}

#[test]
fn slack_width_text_leaf_parent_centring_flip_fails_closed() {
    #[derive(Clone, Copy)]
    struct State {
        spacer_w: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let leaf = text("Hi")
            .key("leaf")
            .font(TextStyle::new(13.0, 400.0))
            .color(Color::WHITE)
            .grow(1.0)
            .shrink();
        let framed = row()
            .key("framed")
            .w(100.0)
            .h(40.0)
            .pl(10.2)
            .fill(rgb(0.15, 0.17, 0.22))
            .center_y()
            .child(leaf)
            .child(el().key("spacer").w(s.spacer_w).h(1.0));
        col().key("root").w_full().h_full().pl(0.4).child(framed)
    }

    // At 1.0x, framed is [0.4, 100.4] (snapped [0, 100]) and leaf starts at 10.6 (round -> 11).
    // With spacer_w = 10.2, leaf is [10.6, 90.2], centred in framed with gap round(10.2) = 10
    // (snapped x0 = 10). Changing spacer_w to 4.0 breaks centring so snapped x0 jumps 10 -> 11
    // even though the exact left edge stays stationary at 10.6.
    let mut rts = make_triple(State { spacer_w: 10.2 }, view, (320.0, 120.0), 1.0);
    for (spacer_w, expect_hits, tag) in [
        (4.0f32, 0usize, "centred->uncentred"),
        (1.0, 1, "uncentred->uncentred"),
        (10.2, 0, "uncentred->centred"),
    ] {
        for r in &mut rts {
            r.update(|st, tx| {
                tx.instant();
                st.spacer_w = spacer_w;
            });
        }
        step_triple(&mut rts);
        let label = format!("parent-centre {tag}");
        assert_parity(&rts, &label);
        assert_shift_rec_parity(&rts, &["leaf"], &label);
        assert_eq!(
            rts[0].paint.keep.or_init().last_slack_text_hits, expect_hits,
            "{label}: strict hits",
        );
        assert_eq!(
            rts[1].paint.keep.or_init().last_slack_text_hits, expect_hits,
            "{label}: copy hits",
        );
    }
}

#[test]
fn slack_width_text_leaf_fractional_scroll_in_scroll_parity() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().key("list").w_full().pt(40.2).gap(4.0);
        for i in 0..4 {
            let leaf = text(format!("Row {i} harbor lantern"))
                .key(format!("leaf-{i}"))
                .font(TextStyle::new(13.0, 500.0))
                .color(Color::WHITE)
                .grow(1.0)
                .shrink()
                .truncate();
            list = list.child(
                row()
                    .key(format!("row-{i}"))
                    .w_full()
                    .h(32.0)
                    .px(36.3)
                    .center_y()
                    .fill(rgb(0.12, 0.14, 0.18))
                    .child(leaf),
            );
        }
        list = list.child(el().w_full().h(600.0));
        col().key("root").w_full().h_full().child(
            col()
                .key("sc")
                .w_full()
                .h(200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let keys = ["leaf-0", "leaf-1", "leaf-2", "leaf-3"];
    for scale in [1.25f32, 1.5] {
        for scroll_y in [17.3f32, 23.7] {
            let mut rts = make_triple((), view, (640.0, 240.0), scale);
            for r in &mut rts {
                r.update(|_, tx| tx.scroll_to_instant("sc", 0.0, scroll_y));
                r.frame(1.0 / 60.0);
            }
            for (step, width) in [(1, 800.0f32), (2, 640.0)] {
                resize_triple(&mut rts, width, 240.0, scale);
                let label = format!("in-scroll scale={scale} sy={scroll_y} step={step} w={width}");
                assert_parity(&rts, &label);
                assert_shift_rec_parity(&rts, &keys, &label);
                assert_eq!(
                    rts[0].paint.keep.or_init().last_slack_text_hits, 4,
                    "{label}: strict slack hits",
                );
                assert_eq!(
                    rts[1].paint.keep.or_init().last_slack_text_hits, 4,
                    "{label}: copy slack hits",
                );
            }
        }
    }
}

#[test]
fn slack_width_text_leaf_sub_half_pixel_width_transition_fails_closed() {
    #[derive(Clone, Copy)]
    struct State {
        inner_w: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let leaf = text("")
            .key("subpx")
            .font(TextStyle::new(13.0, 400.0))
            .color(Color::WHITE)
            .w_full()
            .h(20.0);
        let content = col()
            .w(600.0)
            .h(60.0)
            .pl(10.25)
            .child(row().key("inner").w(s.inner_w).h(40.0).child(leaf));
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(col().key("hx").w(320.0).h(80.0).scroll_x().child(content))
    }

    for scale in [1.0f32, 1.5] {
        // Under fractional scroll rigid[0] = -0.25 at 1.0x, the leaf starts at r_x0 = 10.0 with
        // rest_x0 = 10.25: width < 0.5 px leaves rest.at[0] = 10.25 while width >= 0.5 px snaps
        // rest.at[0] = 10.0, keeping old_r[0] == new_r[0] == 10.0 while changing exact_off[0].
        let mut rts = make_triple(State { inner_w: 0.25 }, view, (360.0, 120.0), scale);
        for r in &mut rts {
            r.update(|_, tx| tx.scroll_to_instant("hx", 0.25, 0.0));
            r.frame(1.0 / 60.0);
        }
        for (inner_w, expect_hits, tag) in [
            (24.0f32, 0usize, "sub-half->wide"),
            (40.0, 1, "wide->wider"),
            (0.25, 0, "wide->sub-half"),
        ] {
            for r in &mut rts {
                r.update(|st, tx| {
                    tx.instant();
                    st.inner_w = inner_w;
                });
            }
            step_triple(&mut rts);
            let label = format!("sub-half scale={scale} {tag}");
            assert_parity(&rts, &label);
            assert_shift_rec_parity(&rts, &["subpx"], &label);
            assert_eq!(
                rts[0].paint.keep.or_init().last_slack_text_hits, expect_hits,
                "{label}: strict hits",
            );
            assert_eq!(
                rts[1].paint.keep.or_init().last_slack_text_hits, expect_hits,
                "{label}: copy hits",
            );
        }
    }
}

#[test]
fn slack_width_text_leaf_left_clipped_visibility_shrink_fails_closed() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    #[derive(Clone, Copy)]
    struct State {
        inner_w: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let leaf = text("Short")
            .key("left-clip")
            .font(TextStyle::new(13.0, 400.0))
            .color(Color::WHITE)
            .w_full()
            .h(20.0);
        let content = col()
            .w(600.0)
            .h(40.0)
            .child(row().key("inner").w(s.inner_w).h(28.0).child(leaf));
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(col().key("hx").w(200.0).h(60.0).scroll_x().child(content))
    }

    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let mut rts = make_triple(State { inner_w: 180.0 }, view, (320.0, 100.0), scale);
        for r in &mut rts {
            r.update(|_, tx| tx.scroll_to_instant("hx", 120.0, 0.0));
            r.frame(1.0 / 60.0);
        }
        for (inner_w, expect_hits, tag) in [
            (220.0f32, 1usize, "still-overlapping-left-clip"),
            (80.0, 0, "shrunk-wholly-left-of-clip"),
        ] {
            for r in &mut rts {
                r.update(|st, tx| {
                    tx.instant();
                    st.inner_w = inner_w;
                });
            }
            step_triple(&mut rts);
            let label = format!("left-clip-shrink scale={scale} {tag}");
            assert_parity(&rts, &label);
            assert_shift_rec_parity(&rts, &["left-clip"], &label);
            assert_eq!(
                rts[0].paint.keep.or_init().last_slack_text_hits, expect_hits,
                "{label}: strict hits",
            );
            assert_eq!(
                rts[1].paint.keep.or_init().last_slack_text_hits, expect_hits,
                "{label}: copy hits",
            );
        }
    }
}

#[test]
fn slack_width_text_leaf_left_clip_1ulp_visibility_boundary_fails_closed() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    #[derive(Clone, Copy)]
    struct State {
        inner_w: f32,
    }

    const SCALE: f32 = 1.75;
    const CLIP_X_PT: f32 = 33.0 / SCALE;

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let leaf = text("Short")
            .key("ulp-clip")
            .font(TextStyle::new(13.0, 400.0))
            .color(Color::WHITE)
            .w_full()
            .h(20.0);
        let content = col()
            .w(600.0)
            .h(40.0)
            .child(row().key("inner").w(s.inner_w).h(28.0).child(leaf));
        col().key("root").w_full().h_full().pl(CLIP_X_PT).child(
            col()
                .key("hx")
                .w(200.0)
                .h(60.0)
                .scroll_x()
                .child(content),
        )
    }

    // At 1.75x with vis_clip[0] = 33.0 and m = 2.0, sr0[2] = 30.999998f32 satisfies
    // `(sr0[2] + m) >= 33.0` (rounds up to 33.0) while `build.rs`'s `sr0[2] >= 33.0 - m`
    // evaluates `30.999998 >= 31.0` as false (invisible).
    assert_eq!((30.999998f32 + 2.0f32).to_bits(), 33.0f32.to_bits());
    assert!(30.999998f32 < 33.0f32 - 2.0f32);

    let boundary_w = 120.0f32 - 2.0f32 / SCALE;
    let mut rts = make_triple(State { inner_w: 180.0 }, view, (320.0, 100.0), SCALE);
    for r in &mut rts {
        r.update(|_, tx| tx.scroll_to_instant("hx", 120.0, 0.0));
        r.frame(1.0 / 60.0);
    }

    for (inner_w, expect_hits, expect_seen, tag) in [
        (220.0f32, 1usize, true, "visible-growth"),
        (boundary_w, 0, false, "1ulp-below-clip-minus-m"),
    ] {
        for r in &mut rts {
            r.update(|st, tx| {
                tx.instant();
                st.inner_w = inner_w;
            });
        }
        step_triple(&mut rts);
        let label = format!("left-clip-1ulp {tag}");
        assert_parity(&rts, &label);
        assert_shift_rec_parity(&rts, &["ulp-clip"], &label);
        let leaf_idx = node_idx(&rts[2], "ulp-clip");
        assert_eq!(
            rts[2].paint.seen.get(leaf_idx).copied(),
            Some(expect_seen),
            "{label}: fresh paint visibility",
        );
        if !expect_seen {
            assert_eq!(
                rts[2].paint.keep.or_init().shift[leaf_idx].cull[2].to_bits(),
                33.0f32.to_bits(),
                "{label}: expected cull[2] = sr0[2] + m to round up to 33.0",
            );
        }
        assert_eq!(
            rts[0].paint.keep.or_init().last_slack_text_hits, expect_hits,
            "{label}: strict hits",
        );
        assert_eq!(
            rts[1].paint.keep.or_init().last_slack_text_hits, expect_hits,
            "{label}: copy hits",
        );
    }
}
