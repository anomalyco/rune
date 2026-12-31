//! Deterministic parity and fail-closed unit tests for 2D `(ddx, ddy)` and pure vertical
//! `(0, ddy)` rigid layout-translation `PaintKeep` reuse across `1.0x`, `1.25x`, `1.5x`, and `2.0x`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::super::layout_shift_tests::{assert_triple_parity, make_triple, rgb, step_triple};
use super::offscreen::take_offscreen_subtree_skip_ranges;
use crate::{
    Color, Cx, El, Icon, Link, Runtime, ScrollSpec, Span, Spring, TextStyle, col, el, icon, memo,
    rich, row, text,
};

static CARD_ICON: Icon = Icon {
    name: "xy-layout-shift-card-icon",
    view: 16.0,
    body: r#"<path d="M2 2h12v12H2z" fill="currentColor"/>"#,
};

const SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn assert_xy_parity<S: 'static>(rts: &[Box<Runtime<S>>; 3], label: &str) {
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

fn click_node<S: 'static>(rts: &mut [Box<Runtime<S>>; 3], key: &str, label: &str) {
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
    let card_id = rts[1].tree.node(card_idx).id;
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

fn assert_contain_parity<S: 'static>(rts: &[Box<Runtime<S>>; 3], label: &str) {
    assert_xy_parity(rts, label);
    let [_, copied, fresh] = rts;
    for idx in 0..copied.paint.inh_scratch.len() {
        let (h1, h2) = (copied.paint.inh_scratch[idx], fresh.paint.inh_scratch[idx]);
        assert_eq!(h1.rigid.map(f32::to_bits), h2.rigid.map(f32::to_bits), "{label}: rigid[{idx}]");
        let (c1, c2) = (copied.paint.inh_cold_of(&h1), fresh.paint.inh_cold_of(&h2));
        assert_eq!(
            c1.snap_steady.map(f32::to_bits), c2.snap_steady.map(f32::to_bits),
            "{label}: snap_steady[{idx}]"
        );
        assert_eq!(
            c1.snap_contain.map(f32::to_bits), c2.snap_contain.map(f32::to_bits),
            "{label}: snap_contain[{idx}]"
        );
    }
}

#[test]
fn paint_contained_constant_origin_integer_px_shifts_including_ulp_27px() {
    #[derive(Clone)]
    struct State { spacer_w: f32, clicks: usize }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let card = memo("card", (), || {
            col()
                .key("card")
                .w(320.0)
                .padding(12.0)
                .gap(8.0)
                .radius(8.0)
                .fill(rgb(0.14, 0.17, 0.22))
                .border(1.0, rgb(0.30, 0.36, 0.46))
                .child(text("Contained rigid shift").font(TextStyle::new(14.0, 500.0)).color(Color::WHITE))
                .child(
                    row().gap(8.0).center_y()
                        .child(icon(&CARD_ICON, 16.0).color(rgb(0.65, 0.78, 0.96)))
                        .child(text("Badge").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE)),
                )
                .child(
                    row().key("action-btn").size(140.0, 32.0).radius(6.0).center()
                        .fill(rgb(0.22, 0.46, 0.86))
                        .on_press(|st: &mut State| st.clicks += 1)
                        .child(text("Run").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE)),
                )
        });
        row().w_full().h_full().paint_contained([44.0, 36.0])
            .child(el().key("spacer").w(s.spacer_w).h(240.0))
            .child(card)
    }
    let grid = rune_motion::snap::grid;
    for scale in [1.0_f32, 1.5, 1.0520834] {
        let mut rts = make_triple(State { spacer_w: grid(100.0 / scale, scale), clicks: 0 }, view, (1000.0, 480.0), scale, false);
        for target_px in [127.0_f32, 143.0, 116.0] {
            let before = rts[1].paint.keep.or_init().stats.shifted_hits;
            let next_w = grid(target_px / scale, scale);
            for r in &mut rts { r.update(|s, tx| { tx.instant(); s.spacer_w = next_w; }); }
            step_triple(&mut rts, 1.0 / 60.0);
            let label = format!("contained-const scale={scale} target_px={target_px}");
            assert_contain_parity(&rts, &label);
            assert!(rts[1].paint.keep.or_init().stats.shifted_hits > before, "{label}: expected shifted_hits > {before}");
        }
        click_node(&mut rts, "action-btn", &format!("contained-const scale={scale}"));
        for rt in &rts { assert_eq!(rt.state.clicks, 1, "scale={scale}: shifted button hit missed"); }
    }
}

#[test]
fn paint_contained_centered_hover_hidden_and_selectable_link_at_nonpow2() {
    #[derive(Clone)]
    struct State { main_w: f32, card_w: f32, clicks: usize }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let cw = s.card_w;
        let row_card = memo("row-card", cw.to_bits(), move || {
            row().key("row-card").size(cw, 64.0).px(12.0).gap(8.0).center_y().hover_group()
                .fill(rgb(0.15, 0.18, 0.24)).border(1.0, rgb(0.28, 0.32, 0.40))
                .child(
                    text("Open docs now").font(TextStyle::new(13.0, 400.0)).color(Color::WHITE)
                        .selectable(true).link(Link::new(5..9, "https://example.com")),
                )
                .child(
                    row().key("hover-act").size(28.0, 24.0).center().group_opacity(0.0, 1.0)
                        .fill(rgb(0.30, 0.50, 0.85)).on_press(|st: &mut State| st.clicks += 1)
                        .child(text("X").font(TextStyle::new(11.0, 500.0)).color(Color::WHITE)),
                )
        });
        col().size(1000.0, 400.0).child(col().w(s.main_w).h(300.0).center().paint_contained([44.0, 36.0]).child(row_card))
    }
    let scale = 1.0520834_f32;
    let grid = rune_motion::snap::grid;
    let card_w = grid(300.0 / scale, scale);
    let mut rts = make_triple(State { main_w: grid(700.0 / scale, scale), card_w, clicks: 0 }, view, (1000.0, 400.0), scale, false);
    let before = rts[1].paint.keep.or_init().stats.shifted_hits;
    let next_w = grid(646.0 / scale, scale);
    for r in &mut rts { r.update(|s, tx| { tx.instant(); s.main_w = next_w; }); }
    step_triple(&mut rts, 1.0 / 60.0);
    assert_contain_parity(&rts, "centered-hover-hidden-link-27px");
    assert!(rts[1].paint.keep.or_init().stats.shifted_hits > before, "expected shifted_hits > {before} for centered row");
    assert_eq!(rts[1].state.clicks, 0);
}

#[test]
fn paint_contained_self_rigid_horizontal_shift_parity() {
    #[derive(Clone)]
    struct State { x: f32, y: f32, tint: bool, dirty_parent: bool }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let make_child = || {
            memo("side-child", (), || {
                col().key("side-child").size(160.0, 80.0).padding(8.0).gap(6.0)
                    .fill(rgb(0.20, 0.25, 0.34)).border(1.0, rgb(0.36, 0.42, 0.54))
                    .child(text("Inside self origin").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE))
                    .child(el().size(24.0, 12.0).fill(rgb(0.45, 0.78, 0.55)))
            })
        };
        let bg = if s.tint { rgb(0.24, 0.18, 0.22) } else { rgb(0.14, 0.16, 0.21) };
        let pane = if s.dirty_parent {
            col().key("side-col").size(200.0, 120.0).padding(12.0).fill(bg).paint_contained_self().child(make_child())
        } else {
            memo("side-col", (), move || {
                col().key("side-col").size(200.0, 120.0).padding(12.0).fill(bg).paint_contained_self().child(make_child())
            })
        };
        col().w_full().h_full().paint_contained([44.0, 36.0])
            .child(el().key("top-pad").w_full().h(s.y))
            .child(row().w_full().h(200.0).child(el().key("left-pad").w(s.x).h(200.0).fill(if s.y > 40.0 { rgb(0.08, 0.08, 0.09) } else { rgb(0.06, 0.06, 0.07) })).child(pane))
    }
    let grid = rune_motion::snap::grid;
    for scale in [1.0_f32, 1.5, 1.0520834] {
        for dirty_parent in [false, true] {
            let mut rts = make_triple(
                State { x: grid(100.0 / scale, scale), y: 36.0, tint: false, dirty_parent },
                view, (800.0, 360.0), scale, false,
            );
            for (step, target_px) in [127.0_f32, 111.0].into_iter().enumerate() {
                let before = rts[1].paint.keep.or_init().stats.shifted_hits;
                let nx = grid(target_px / scale, scale);
                for r in &mut rts {
                    r.update(|s, tx| { tx.instant(); s.x = nx; if s.dirty_parent { s.tint = !s.tint; } });
                }
                step_triple(&mut rts, 1.0 / 60.0);
                let label = format!("self-origin scale={scale} dirty={dirty_parent} step={step}");
                assert_contain_parity(&rts, &label);
                assert!(rts[1].paint.keep.or_init().stats.shifted_hits > before, "{label}: expected shifted_hits > {before}");
            }
            if !dirty_parent {
                let before = rts[1].paint.keep.or_init().stats.shifted_hits;
                for r in &mut rts { r.update(|s, tx| { tx.instant(); s.y += 16.0; }); }
                step_triple(&mut rts, 1.0 / 60.0);
                assert_contain_parity(&rts, &format!("self-origin-y-bail scale={scale}"));
                assert_eq!(rts[1].paint.keep.or_init().stats.shifted_hits, before, "vertical SelfOrigin shift must fail closed");
            }
        }
    }
}

#[test]
fn fractional_nonpow2_shift_fails_closed_and_offscreen_contained_skips() {
    #[derive(Clone)]
    struct FracState { x: f32 }
    fn frac_view(s: &FracState, _: &mut Cx<FracState>) -> El {
        let card = memo("fc", (), || {
            col().key("fc").size(200.0, 60.0).padding(8.0).fill(rgb(0.16, 0.20, 0.26))
                .child(text("No frac shift").font(TextStyle::new(13.0, 400.0)).color(Color::WHITE))
        });
        row().w_full().h_full().paint_contained([44.0, 36.0]).child(el().w(s.x).h(100.0)).child(card)
    }
    let s = 1.0520834_f32;
    let mut fr = make_triple(FracState { x: rune_motion::snap::grid(100.0 / s, s) }, frac_view, (600.0, 200.0), s, false);
    for r in &mut fr { r.update(|st, tx| { tx.instant(); st.x += 3.7; }); }
    step_triple(&mut fr, 1.0 / 60.0);
    assert_contain_parity(&fr, "frac-3.7pt-nonpow2");
    assert_eq!(fr[1].paint.keep.or_init().stats.shifted_hits, 0, "fractional +3.7 pt shift must fail closed");

    fn thin_view(st: &FracState, _: &mut Cx<FracState>) -> El {
        let thin = memo("thin", (), || el().key("thin").size(0.25, 20.0).fill(Color::WHITE));
        row().w_full().h_full().paint_contained([44.0, 36.0]).child(el().w(st.x).h(40.0)).child(thin)
    }
    let mut th = make_triple(FracState { x: rune_motion::snap::grid(27.0 / s, s) }, thin_view, (200.0, 80.0), s, false);
    for r in &mut th { r.update(|st, tx| { tx.instant(); st.x = rune_motion::snap::grid(54.0 / s, s); }); }
    step_triple(&mut th, 1.0 / 60.0);
    assert_contain_parity(&th, "sub-half-px-ulp-bail");
    assert_eq!(th[1].paint.keep.or_init().stats.shifted_hits, 0, "sub-half-px ULP wobble must fail closed");

    #[derive(Clone)]
    struct OffState { tick: u32 }
    fn off_view(st: &OffState, _: &mut Cx<OffState>) -> El {
        let bg = if st.tick % 2 == 1 { rgb(0.28, 0.20, 0.24) } else { rgb(0.14, 0.16, 0.20) };
        col().w_full().h_full().paint_contained([44.0, 36.0]).child(
            col().key("vp").size(320.0, 120.0).scroll(ScrollSpec::default()).child(
                col().w_full()
                    .child(el().w_full().h(400.0).fill(rgb(0.08, 0.09, 0.11)))
                    .child(col().key("off-row").w_full().h(30.0).fill(bg).child(el().key("off-leaf").size(20.0, 10.0).fill(Color::WHITE))),
            ),
        )
    }
    for scale in [1.0_f32, 1.0520834] {
        let mut rts = make_triple(OffState { tick: 0 }, off_view, (400.0, 200.0), scale, false);
        let (off_row, off_leaf) = (node_idx(&rts[1], "off-row"), node_idx(&rts[1], "off-leaf"));
        for r in &mut rts { r.update(|st, tx| { tx.instant(); st.tick = 1; }); }
        rts[0].frame(1.0 / 60.0);
        let _ = take_offscreen_subtree_skip_ranges();
        rts[1].frame(1.0 / 60.0);
        let skips = take_offscreen_subtree_skip_ranges();
        rts[2].paint.keep.or_insert().off_once = true;
        rts[2].frame(1.0 / 60.0);
        assert!(skips.iter().any(|&(a, b)| a == off_row && b == off_leaf + 1), "scale={scale}: offscreen contained subtree must skip; got {skips:?}");
        assert_contain_parity(&rts, &format!("offscreen-contained-skip scale={scale}"));
        for r in &mut rts { r.update(|_, tx| { tx.instant(); tx.scroll_to_instant("vp", 0.0, 360.0); }); }
        step_triple(&mut rts, 1.0 / 60.0);
        assert!(rts[1].paint.seen[off_row], "scale={scale}: off-row should be visible after scroll");
        assert_contain_parity(&rts, &format!("offscreen-contained-reveal scale={scale}"));
    }
}

#[test]
fn hit_slop_preserved_across_layout_shift_and_scroll_at_fractional_scales() {
    #[derive(Clone)]
    struct SlopState {
        above: f32,
        in_scroll: bool,
        presses: u32,
        clipped_presses: u32,
    }

    fn slop_view(s: &SlopState, _: &mut Cx<SlopState>) -> El {
        let content = col()
            .w_full()
            .child(el().w_full().h(s.above))
            .child(
                row()
                    .key("row")
                    .padding(12.0)
                    .gap(16.0)
                    .fill(rgb(0.14, 0.16, 0.20))
                    .child(
                        el().key("btn")
                            .size(20.0, 20.0)
                            .fill(rgb(0.22, 0.46, 0.86))
                            .hit_slop_edges(4.0, 6.0, 5.0, 3.0)
                            .on_press(|st: &mut SlopState| st.presses += 1),
                    )
                    .child(
                        col()
                            .padding(4.0)
                            .clip_soft(0.0)
                            .child(
                                el().key("clipped-btn")
                                    .size(20.0, 20.0)
                                    .fill(rgb(0.30, 0.56, 0.42))
                                    .hit_slop(8.0)
                                    .on_press(|st: &mut SlopState| st.clipped_presses += 1),
                            ),
                    )
                    .child(
                        el().key("zero-btn")
                            .size(20.0, 20.0)
                            .fill(rgb(0.40, 0.40, 0.45))
                            .hit_slop(4.0)
                            .hit_slop(0.0)
                            .on_press(|_: &mut SlopState| {}),
                    ),
            );
        if s.in_scroll {
            col().w_full().h_full().child(
                col()
                    .key("vp")
                    .size(300.0, 240.0)
                    .scroll(ScrollSpec::default())
                    .child(content.child(el().w_full().h(400.0))),
            )
        } else {
            content.h_full()
        }
    }

    fn press_at(rt: &mut Runtime<SlopState>, x: f32, y: f32) {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    fn elem_rect(rt: &Runtime<SlopState>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key:?}"))
            .rect
    }

    for spatial in [false, true] {
        let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(spatial);
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            for in_scroll in [false, true] {
                let label = format!("hit-slop spatial={spatial} scale={scale} scroll={in_scroll}");
                let init = SlopState { above: 40.0, in_scroll, presses: 0, clipped_presses: 0 };
                let mut rts = make_triple(init, slop_view, (300.0, 300.0), scale, false);
                let before = rts[1].paint.keep.or_init().stats.shifted_hits;
                for r in &mut rts {
                    r.update(|st, tx| {
                        tx.instant();
                        st.above = 48.0;
                    });
                }
                step_triple(&mut rts, 1.0 / 60.0);
                assert_xy_parity(&rts, &format!("{label} shift"));
                assert!(
                    rts[1].paint.keep.or_init().stats.shifted_hits > before,
                    "{label}: expected PaintKeep layout_shift reuse"
                );

                // Verify presses inside all four asymmetric slop edges and rejection outside,
                // starting on the kept copy immediately after the layout shift.
                let [x, y, w, h] = elem_rect(&rts[1], "btn");
                let (cx, cy) = (x + w * 0.5, y + h * 0.5);
                for (px, py, expect) in [
                    (cx, y - 3.0, 1),
                    (x + w + 5.0, cy, 2),
                    (cx, y + h + 4.0, 3),
                    (x - 2.0, cy, 4),
                    (x - 5.0, cy, 4),
                ] {
                    press_at(&mut rts[1], px, py);
                    assert_eq!(rts[1].state.presses, expect, "{label}: press at ({px}, {py})");
                }

                // Parent clip (4 pt padding) must still clip the 8 pt slop on `clipped-btn`.
                let [bx, by, bw, _] = elem_rect(&rts[1], "clipped-btn");
                press_at(&mut rts[1], bx + bw * 0.5, by - 6.0);
                assert_eq!(rts[1].state.clipped_presses, 0, "{label}: clipped slop must not hit");
                press_at(&mut rts[1], bx + bw * 0.5, by - 2.0);
                assert_eq!(rts[1].state.clipped_presses, 1, "{label}: unclipped slop must hit");

                if in_scroll {
                    let init_s = SlopState { above: 40.0, in_scroll: true, presses: 0, clipped_presses: 0 };
                    let mut srts = make_triple(init_s, slop_view, (300.0, 300.0), scale, false);
                    for (step, sy) in [8.0_f32, 13.0, 19.0].into_iter().enumerate() {
                        for r in &mut srts {
                            r.update(|_, tx| {
                                tx.instant();
                                tx.scroll_to_instant("vp", 0.0, sy);
                            });
                        }
                        step_triple(&mut srts, 1.0 / 60.0);
                        assert_eq!(
                            srts[0].paint_keep_mismatches(),
                            0,
                            "{label} scroll-step={step}: strict mismatch"
                        );
                        let [sx, sy0, sw, _] = elem_rect(&srts[1], "btn");
                        let prev = srts[1].state.presses;
                        press_at(&mut srts[1], sx + sw * 0.5, sy0 - 3.0);
                        assert_eq!(
                            srts[1].state.presses,
                            prev + 1,
                            "{label} scroll-step={step}: top hit_slop lost after scroll"
                        );
                        srts[0].state.presses = srts[1].state.presses;
                        srts[2].state.presses = srts[1].state.presses;
                    }
                }
            }
        }
    }
}
