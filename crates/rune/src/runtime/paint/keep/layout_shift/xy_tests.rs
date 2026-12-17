//! Deterministic parity and fail-closed unit tests for 2D `(ddx, ddy)` and pure vertical
//! `(0, ddy)` rigid layout-translation `PaintKeep` reuse across `1.0x`, `1.25x`, `1.5x`, and `2.0x`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::super::layout_shift_tests::{assert_triple_parity, make_triple, rgb, step_triple};
use crate::{
    Color, Cx, El, Icon, Runtime, ScrollSpec, Span, Spring, TextStyle, col, el, icon, memo, rich,
    row, text,
};

static CARD_ICON: Icon = Icon {
    name: "xy-layout-shift-card-icon",
    view: 16.0,
    body: r#"<path d="M2 2h12v12H2z" fill="currentColor"/>"#,
};

const SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn assert_xy_parity<S: 'static>(rts: &[Runtime<S>; 3], label: &str) {
    assert_triple_parity(rts, label);
    #[cfg(debug_assertions)]
    {
        assert_eq!(rts[0].paint.keep.or_init().check_mismatches, 0, "{label}: check_mismatches");
        assert_eq!(rts[0].paint.keep.or_init().verify_mismatches, 0, "{label}: verify_mismatches");
    }
    assert_eq!(
        rts[1].scroll.sticky_frame, rts[2].scroll.sticky_frame,
        "{label}: copied and fresh sticky_frame differ"
    );
    assert_eq!(
        rts[1].hit.help_hits.len(),
        rts[2].hit.help_hits.len(),
        "{label}: help_hits len differs"
    );
    for (idx, (a, b)) in rts[1].hit.help_hits.iter().zip(&rts[2].hit.help_hits).enumerate() {
        assert_eq!(a.0, b.0, "{label}: help_hits[{idx}] id differs");
        assert_eq!(
            a.1.map(f32::to_bits),
            b.1.map(f32::to_bits),
            "{label}: help_hits[{idx}] rect differs"
        );
        assert_eq!(a.2, b.2, "{label}: help_hits[{idx}] seq differs");
    }
}

fn click_node<S: 'static>(rts: &mut [Runtime<S>; 3], key: &str, label: &str) {
    let idx = node_idx(&rts[1], key);
    let r = rts[1].paint.drawn[idx];
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    for rt in rts.iter_mut() {
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
    }
    step_triple(rts, 0.0);
    assert_xy_parity(rts, &format!("{label} post-click"));
}

#[test]
fn pure_vertical_bottom_docked_composer_with_shadow_bleed_parity() {
    #[derive(Clone)]
    struct ComposerState {
        body_h: f32,
        sends: usize,
    }

    fn flow_composer_view(s: &ComposerState, _: &mut Cx<ComposerState>) -> El {
        let composer = memo("composer", (), || {
            row()
                .key("composer")
                .w_full()
                .h(56.0)
                .px(16.0)
                .center_y()
                .justify_between()
                .fill(rgb(0.14, 0.16, 0.20))
                .shadow(0.0, 3.0, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.45 })
                .motion(Spring::NONE)
                .child(
                    text("Message composer footer")
                        .font(TextStyle::new(14.0, 500.0))
                        .color(Color::WHITE),
                )
                .child(
                    el().key("send-btn")
                        .size(64.0, 32.0)
                        .radius(6.0)
                        .fill(rgb(0.22, 0.46, 0.86))
                        .on_press(|st: &mut ComposerState| st.sends += 1),
                )
        });
        col()
            .w_full()
            .h_full()
            .fill(rgb(0.08, 0.09, 0.11))
            .child(el().key("body").w_full().h(s.body_h).motion(Spring::NONE))
            .child(composer)
    }

    for scale in SCALES {
        let mut rts = make_triple(
            ComposerState { body_h: 160.0, sends: 0 },
            flow_composer_view,
            (600.0, 600.0),
            scale,
            false,
        );
        let comp_idx = node_idx(&rts[1], "composer");
        assert!(
            rts[1].paint.keep.or_init().shift[comp_idx].cull[0] < 0.0,
            "scale={scale}: full-width x=0 shadowed composer must have negative cull[0]"
        );
        for step in 1..=3 {
            let before = rts[1].paint.keep.or_init().stats.shifted_hits;
            for r in &mut rts {
                r.update(|s, tx| {
                    tx.instant();
                    s.body_h += 8.0;
                });
            }
            step_triple(&mut rts, 1.0 / 60.0);
            let label = format!("composer-flow scale={scale} step={step}");
            assert_xy_parity(&rts, &label);
            assert!(
                rts[1].paint.keep.or_init().stats.shifted_hits > before,
                "{label}: pure vertical (0, ddy) shift must reuse despite cull[0] < 0"
            );
        }
        click_node(&mut rts, "send-btn", &format!("composer-flow scale={scale}"));
        for rt in &rts {
            assert_eq!(rt.state.sends, 1, "scale={scale}: shifted send button hit missed");
        }
    }

    // Bottom-pinned footer under viewport height resize: reuses at pow2 scales and fails closed
    // cleanly at non-pow2 scales when viewport edges change (`vp_edges != 0 && !pow2`).
    fn pinned_footer_view(_: &(), _: &mut Cx<()>) -> El {
        let footer = memo("pinned-footer", (), || {
            row()
                .key("pinned-footer")
                .pin(Some(0.0), None, Some(0.0), Some(32.0))
                .h(56.0)
                .px(16.0)
                .center_y()
                .fill(rgb(0.15, 0.17, 0.22))
                .shadow(0.0, 3.0, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.45 })
                .motion(Spring::NONE)
                .child(
                    text("Docked footer")
                        .font(TextStyle::new(13.0, 500.0))
                        .color(Color::WHITE),
                )
        });
        col().w_full().h_full().fill(rgb(0.08, 0.09, 0.11)).child(footer)
    }

    for scale in SCALES {
        let mut rts = make_triple((), pinned_footer_view, (600.0, 600.0), scale, false);
        let pow2 = scale == 1.0 || scale == 2.0;
        let before = rts[1].paint.keep.or_init().stats.shifted_hits;
        for r in &mut rts {
            r.set_viewport((600.0, 648.0), scale);
        }
        step_triple(&mut rts, 1.0 / 60.0);
        let label = format!("composer-pinned-vp scale={scale}");
        assert_xy_parity(&rts, &label);
        if pow2 {
            assert!(
                rts[1].paint.keep.or_init().stats.shifted_hits > before,
                "{label}: bottom-pinned footer must reuse on pow2 viewport height resize"
            );
        }
    }
}

#[test]
fn width_drag_paragraph_wrap_pushes_50_sibling_cards_vertically() {
    #[derive(Clone)]
    struct WrapState {
        para_w: f32,
        clicks: usize,
    }

    const CARD_COUNT: usize = 50;

    fn wrap_view(s: &WrapState, _: &mut Cx<WrapState>) -> El {
        let mut list = col().w(660.0).gap(4.0).pl(16.0).pt(20.0).child(
            col().key("wrap-box").w(s.para_w).motion(Spring::NONE).child(
                text(
                    "Dragging this pane narrower forces the leading summary paragraph onto extra \
                     wrapped lines so every sibling card below translates rigidly downward without \
                     changing its own layout width or height.",
                )
                .key("wrap-para")
                .wrap()
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(Color::WHITE),
            ),
        );
        for i in 0..CARD_COUNT {
            let key = format!("card-{i:02}");
            let card = memo(key.as_str(), (), move || {
                row()
                    .key(format!("card-{i:02}"))
                    .size(480.0, 32.0)
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .radius(4.0)
                    .fill(rgb(0.14, 0.16, 0.21))
                    .motion(Spring::NONE)
                    .on_press(|st: &mut WrapState| st.clicks += 1)
                    .child(icon(&CARD_ICON, 16.0).color(rgb(0.65, 0.78, 0.96)))
                    .child(
                        rich(
                            format!("Card {i:02} summary payload"),
                            vec![
                                Span { color: Some(rgb(0.95, 0.72, 0.32)), ..Span::new(0, 7) },
                                Span { color: Some(rgb(0.86, 0.90, 0.96)), ..Span::new(8, 15) },
                            ],
                        )
                        .font(TextStyle::new(13.0, 400.0)),
                    )
            });
            list = list.child(card);
        }
        el().w_full().h_full().fill(rgb(0.07, 0.08, 0.10)).child(list)
    }

    for scale in SCALES {
        let mut rts = make_triple(
            WrapState { para_w: 620.0, clicks: 0 },
            wrap_view,
            (720.0, 2400.0),
            scale,
            false,
        );
        let first_idx = node_idx(&rts[1], "card-00");
        let y_before = rts[1].paint.drawn[first_idx][1];
        let shifted_before = rts[1].paint.keep.or_init().stats.shifted_hits;
        for r in &mut rts {
            r.update(|s, tx| {
                tx.instant();
                s.para_w = 240.0;
            });
        }
        step_triple(&mut rts, 1.0 / 60.0);
        let label = format!("wrap-50-cards scale={scale}");
        assert_xy_parity(&rts, &label);
        let y_after = rts[1].paint.drawn[first_idx][1];
        assert!(y_after > y_before, "{label}: paragraph wrap must push cards downward ({y_before} -> {y_after})");
        let ddy_px = (y_after - y_before) * scale;
        assert_eq!(
            ddy_px,
            ddy_px.trunc(),
            "{label}: lh(20.0) wrap delta must land on whole device pixels (got {ddy_px})"
        );
        assert!(
            rts[1].paint.keep.or_init().frame_hits as usize >= CARD_COUNT,
            "{label}: frame_hits ({}) must cover all {CARD_COUNT} sibling cards",
            rts[1].paint.keep.or_init().frame_hits
        );
        assert!(
            rts[1].paint.keep.or_init().stats.shifted_hits >= shifted_before + CARD_COUNT as u64,
            "{label}: expected shifted_hits delta >= {CARD_COUNT}"
        );
        click_node(&mut rts, "card-49", &label);
        for rt in &rts {
            assert_eq!(rt.state.clicks, 1, "{label}: shifted 50th card hit missed");
        }
    }
}

#[test]
fn diagonal_corner_resize_nested_clips_rounds_layers_hover_sticky_parity() {
    #[derive(Clone)]
    struct DiagState {
        pad_x: f32,
        pad_y: f32,
        clicks: usize,
    }

    fn diag_card(pinned: bool) -> El {
        memo("diag-card", pinned, move || {
            let mut card = col().key("diag-card");
            if pinned {
                card = card.pin(None, None, Some(24.0), Some(24.0));
            }
            card
                .size(240.0, 140.0)
                .px(10.0)
                .py(10.0)
                .gap(6.0)
                .radius(10.0)
                .clip_rounded(10.0)
                .fill(rgb(0.14, 0.17, 0.22))
                .motion(Spring::NONE)
                .child(
                    col().key("inner-clip").size(200.0, 28.0).clip_soft(0.0).child(
                        text("Nested clipped line")
                            .font(TextStyle::new(12.0, 400.0))
                            .color(Color::WHITE),
                    ),
                )
                .child(
                    el().key("inner-round")
                        .size(160.0, 20.0)
                        .radius(6.0)
                        .clip_rounded(6.0)
                        .fill(rgb(0.22, 0.30, 0.42)),
                )
                .child(
                    row()
                        .key("inner-layer")
                        .size(180.0, 22.0)
                        .gap(6.0)
                        .layer_opacity(0.75)
                        .child(el().size(18.0, 18.0).fill(rgb(0.75, 0.38, 0.32)))
                        .child(text("Layer").font(TextStyle::new(11.0, 500.0)).color(Color::WHITE)),
                )
                .child(
                    row()
                        .key("inner-hover")
                        .size(180.0, 24.0)
                        .gap(6.0)
                        .hover_group()
                        .fill(rgb(0.18, 0.20, 0.26))
                        .on_press(|st: &mut DiagState| st.clicks += 1)
                        .child(
                            el().size(16.0, 16.0)
                                .fill(rgb(0.30, 0.40, 0.50))
                                .group_fill(rgb(0.55, 0.78, 0.96)),
                        ),
                )
        })
    }

    fn sticky_scroller() -> El {
        col()
            .key("sc")
            .size(320.0, 240.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("sc-content")
                    .w_full()
                    .child(
                        el().key("sticky-hdr")
                            .w_full()
                            .h(32.0)
                            .fill(rgb(0.16, 0.22, 0.30))
                            .sticky_top(0.0),
                    )
                    .child(el().key("sc-body").w_full().h(640.0).fill(rgb(0.09, 0.11, 0.14))),
            )
    }

    // 1. Diagonal viewport corner resize with pinned card and sticky band present.
    fn corner_view(_: &DiagState, _: &mut Cx<DiagState>) -> El {
        col()
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.09))
            .child(sticky_scroller())
            .child(diag_card(true))
    }

    for scale in SCALES {
        let mut rts = make_triple(
            DiagState { pad_x: 0.0, pad_y: 0.0, clicks: 0 },
            corner_view,
            (800.0, 600.0),
            scale,
            false,
        );
        let pow2 = scale == 1.0 || scale == 2.0;
        for (step, (w, h)) in [(0, (864.0, 648.0)), (1, (784.0, 568.0))] {
            let before = rts[1].paint.keep.or_init().stats.shifted_hits;
            for r in &mut rts {
                r.set_viewport((w, h), scale);
            }
            step_triple(&mut rts, 1.0 / 60.0);
            let label = format!("diag-corner-vp scale={scale} step={step}");
            assert_xy_parity(&rts, &label);
            if pow2 {
                assert!(
                    rts[1].paint.keep.or_init().stats.shifted_hits > before,
                    "{label}: diagonal corner resize must reuse pinned card at pow2 scale"
                );
            }
        }
    }

    // 2. Fixed-viewport diagonal translation across all 4 scales (including non-pow2 1.25x/1.5x).
    fn pad_view(s: &DiagState, _: &mut Cx<DiagState>) -> El {
        col()
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.09))
            .child(sticky_scroller())
            .child(el().w_full().h(460.0).pl(s.pad_x).pt(s.pad_y).child(diag_card(false)))
    }

    for scale in SCALES {
        let mut rts = make_triple(
            DiagState { pad_x: 40.0, pad_y: 40.0, clicks: 0 },
            pad_view,
            (900.0, 700.0),
            scale,
            false,
        );
        for (step, (px, py)) in [(0, (56.0, 60.0)), (1, (48.0, 52.0))] {
            let before = rts[1].paint.keep.or_init().stats.shifted_hits;
            for r in &mut rts {
                r.update(|s, tx| {
                    tx.instant();
                    s.pad_x = px;
                    s.pad_y = py;
                });
            }
            step_triple(&mut rts, 1.0 / 60.0);
            let label = format!("diag-pad scale={scale} step={step}");
            assert_xy_parity(&rts, &label);
            assert!(
                rts[1].paint.keep.or_init().stats.shifted_hits > before,
                "{label}: diagonal integer-pixel shift must reuse at all scales"
            );
        }
        click_node(&mut rts, "inner-hover", &format!("diag-pad scale={scale}"));
        for rt in &rts {
            assert_eq!(rt.state.clicks, 1, "scale={scale}: diagonal-shifted hover group hit missed");
        }
    }
}

#[test]
fn fractional_subpixel_y_and_active_y_spring_glide_fail_closed() {
    #[derive(Clone)]
    struct ShiftYState {
        y: f32,
        spring: bool,
    }

    fn shift_y_view(s: &ShiftYState, _: &mut Cx<ShiftYState>) -> El {
        let spr = if s.spring { Spring::new(0.42, 0.0) } else { Spring::NONE };
        let card = col()
            .key("y-card")
            .size(280.0, 64.0)
            .px(12.0)
            .py(12.0)
            .motion(spr)
            .fill(rgb(0.14, 0.18, 0.24))
            .child(
                text("Vertical fail-closed card")
                    .font(TextStyle::new(13.0, 500.0))
                    .color(Color::WHITE),
            );
        col()
            .w(400.0)
            .h(400.0)
            .pl(16.0)
            .fill(rgb(0.08, 0.09, 0.11))
            .child(el().key("y-pad").w(280.0).h(s.y).motion(spr))
            .child(card)
    }

    // 1. Fractional subpixel ddy_px must fail closed with zero parity drift.
    for (scale, frac_y) in [(1.0_f32, 40.5_f32), (1.25, 40.25), (1.5, 40.5), (2.0, 40.25)] {
        let mut rts = make_triple(
            ShiftYState { y: 40.0, spring: false },
            shift_y_view,
            (400.0, 400.0),
            scale,
            false,
        );
        let before = rts[1].paint.keep.or_init().stats.shifted_hits;
        for r in &mut rts {
            r.update(|s, tx| {
                tx.instant();
                s.y = frac_y;
            });
        }
        step_triple(&mut rts, 1.0 / 60.0);
        let label = format!("frac-y scale={scale}");
        assert_xy_parity(&rts, &label);
        assert_eq!(
            rts[1].paint.keep.or_init().stats.shifted_hits, before,
            "{label}: fractional subpixel ddy_px must fail closed"
        );
    }

    // 2. Active Y-spring glide must fail closed while gliding with zero parity drift.
    let mut rts = make_triple(
        ShiftYState { y: 40.0, spring: true },
        shift_y_view,
        (400.0, 400.0),
        1.0,
        false,
    );
    for r in &mut rts {
        r.update(|s, _| s.y = 200.0);
    }
    let card_idx = node_idx(&rts[1], "y-card");
    let card_id = rts[1].tree.nodes[card_idx].id;
    let mut gliding_steps = 0usize;
    for step in 1..=30 {
        let prev_y = rts[1].paint.drawn[card_idx][1];
        let before = rts[1].paint.keep.or_init().stats.shifted_hits;
        step_triple(&mut rts, 1.0 / 60.0);
        let label = format!("spring-y step={step}");
        assert_xy_parity(&rts, &label);
        let ddy = rts[1].paint.drawn[card_idx][1] - prev_y;
        if ddy != 0.0 && rts[1].scene.rest(card_id).is_some() {
            gliding_steps += 1;
            assert_eq!(
                rts[1].paint.keep.or_init().stats.shifted_hits, before,
                "{label}: active Y-spring glide must fail closed"
            );
        }
    }
    assert!(gliding_steps >= 10, "expected >= 10 active Y-spring glide steps, got {gliding_steps}");

    // 3. 40 px tall child moving off-center inside stationary 101 px tall framing parent
    //    changes snapped height from 39 px to 40 px and must fail closed.
    fn offcenter_y_view(s: &ShiftYState, _: &mut Cx<ShiftYState>) -> El {
        let child = memo("c40-y", (), || {
            el().key("c40-y").size(20.0, 40.0).fill(rgb(0.30, 0.60, 0.90))
        });
        el().w_full().h_full().child(
            col()
                .key("p101-y")
                .size(60.0, 101.0)
                .fill(rgb(0.16, 0.18, 0.22))
                .child(el().key("pad-y").w(20.0).h(s.y))
                .child(child),
        )
    }
    let mut oc = make_triple(
        ShiftYState { y: 30.5, spring: false },
        offcenter_y_view,
        (100.0, 200.0),
        1.0,
        false,
    );
    assert_eq!(oc[1].instances.last().unwrap().rect[3], 39.0);
    for r in &mut oc {
        r.update(|s, tx| {
            tx.instant();
            s.y = 40.5;
        });
    }
    step_triple(&mut oc, 1.0 / 60.0);
    assert_xy_parity(&oc, "offcenter-y-snap-parent");
    assert_eq!(oc[1].instances.last().unwrap().rect[3], 40.0);
    assert_eq!(oc[1].paint.keep.or_init().stats.shifted_hits, 0);
}
