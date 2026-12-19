//! `snap`, `flash` and `changes-twice` on painted properties and pixel regions, recorded from
//! a real runtime: each catches what it should and passes the deliberate version.
use super::*;
use crate::el::motion::MotionIntent;
use crate::{Color, Cx, El, Env, ScrollSpec, Spring, Transition, col, el, oklch};

#[derive(Clone, Copy, Default)]
struct S {
    warm: bool,
    thick: bool,
    swapped: bool,
    carded: bool,
    cross: bool,
    pulse: bool,
}

const AT: (f32, f32, f32, f32) = (40.0, 200.0, 200.0, 80.0);

fn view(s: &S, _: &mut Cx<S>) -> El {
    let (blue, orange, card) = (oklch(0.6, 0.15, 250.0), oklch(0.7, 0.16, 50.0), oklch(0.78, 0.1, 250.0));
    let swatch = el().key("swatch").absolute(40.0, 40.0).size(120.0, 80.0).fill(if s.warm { orange } else { blue })
        .radius(4.0).border(if s.thick { 4.0 } else { 1.0 }, oklch(0.9, 0.02, 250.0));
    let pair = [("a", 300.0, 40.0, orange), ("b", 340.0, 70.0, blue)]
        .map(|(k, x, y, c)| el().key(k).absolute(x, y).size(120.0, 80.0).fill(c));
    let [a, b] = pair;
    let (first, second) = if s.swapped { (b, a) } else { (a, b) };
    let mut page = col().w_full().h_full().fill(oklch(0.18, 0.01, 260.0)).child(swatch).child(first).child(second);
    // The Launch Room's flash: a plate that lands at once, under a card that fades in.
    let (x, y, w, h) = AT;
    let plate = el().key("plate").instant_changes().fill(card);
    let plate = if s.carded { plate.absolute(0.0, 0.0).size(0.0, 0.0) } else { plate.absolute(x, y).size(w, h) };
    if !s.cross {
        page = page.child(plate);
    } else {
        page = page.child(el().key("old").absolute(x, y).size(w, h).fill(card).transition(Transition::opacity()));
    }
    if s.carded || s.cross {
        let fresh = el().key("card").absolute(x, y).size(w, h).fill(card).transition(Transition::opacity());
        page = page.child(fresh);
    }
    if s.pulse {
        page = page.child(el().key("blink").absolute(420.0, 200.0).size(120.0, 80.0).fill(orange).instant_changes());
    }
    page
}

/// Settles on `start`, then makes `change` on a frame of its own: by a hand on the app when
/// `input`, or on its own (a poll, a timer) when not.
fn record(start: S, input: bool, change: impl FnOnce(&mut S, &mut crate::Tx)) -> Run<S> {
    let mut r = Run::new(Runtime::new(start, view, (600.0, 400.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.5);
    r.step();
    if input {
        r.act("tap", |rt| rt.update(change));
    } else {
        r.rt.update(change);
        r.step();
    }
    r
}

fn found(r: &mut Run<S>) -> Vec<(&'static str, String)> {
    r.play(1.0);
    r.finish().into_iter().map(|f| (f.kind, f.element)).collect()
}

#[test]
fn a_colour_that_cross_fades_on_its_own_passes() {
    let mut r = record(S::default(), false, |s, _| s.warm = true);
    assert_eq!(found(&mut r), []);
}

#[test]
fn a_border_that_thickens_on_its_own_snaps_unless_a_hand_asked() {
    let mut r = record(S::default(), false, |s, _| s.thick = true);
    let f = r.play_and_check();
    assert_eq!(f.iter().map(|f| (f.kind, f.element.as_str())).collect::<Vec<_>>(), [("snap", "swatch")], "{f:?}");
    assert!(f[0].detail.starts_with("border-width 1.0 → 4.0"), "{}", f[0].detail);
    let mut tapped = record(S::default(), true, |s, _| s.thick = true);
    assert_eq!(found(&mut tapped), []);
    let mut instant = record(S::default(), false, |s, tx| { s.thick = true; tx.instant(); });
    assert_eq!(found(&mut instant), [], "a Tx::instant commit lands at once by design");
}

#[test]
fn two_surfaces_trading_places_on_their_own_snap_in_the_paint_order() {
    let mut r = record(S::default(), false, |s, _| s.swapped = true);
    let f = r.play_and_check();
    assert!(f.iter().any(|f| f.kind == "snap" && f.detail.starts_with("z-order")), "{f:?}");
    let mut tapped = record(S::default(), true, |s, _| s.swapped = true);
    assert_eq!(found(&mut tapped), []);
}

#[test]
fn a_plate_that_drops_out_before_its_card_fades_in_flashes_in_the_pixels() {
    let mut r = record(S::default(), false, |s, _| s.carded = true);
    let f = r.play_and_check();
    let flash = f.iter().find(|f| f.kind == "flash").unwrap_or_else(|| panic!("{f:?}"));
    assert_eq!(flash.element, "plate (pixels)", "{f:?}");
    assert!(flash.detail.contains("(204×96 pt at 36,192)"), "{}", flash.detail);
    // The fix: both changes on one frame. The card landing at once is the existing `pop-in`.
    let mut fixed = record(S::default(), false, |s, tx| { s.carded = true; tx.instant(); });
    assert_eq!(found(&mut fixed), [("pop-in", "card".to_string())]);
}

#[test]
fn a_deliberate_cross_fade_between_two_surfaces_is_no_flash() {
    let mut r = record(S::default(), false, |s, _| s.cross = true);
    assert_eq!(found(&mut r), []);
}

#[test]
fn a_surface_that_blinks_for_one_frame_flashes_unless_marked_a_pulse() {
    let blink = |r: &mut Run<S>| {
        r.step_n(30);
        r.rt.update(|s, tx| { s.pulse = true; tx.instant(); });
        r.step();
        r.rt.update(|s, tx| { s.pulse = false; tx.instant(); });
        r.step();
    };
    let flashes = |f: Vec<Finding>| f.into_iter().filter(|f| f.kind == "flash").map(|f| f.element).collect::<Vec<_>>();
    let mut r = record(S::default(), false, |_, _| {});
    blink(&mut r);
    let f = r.play_and_check();
    assert!(f.iter().any(|f| f.kind == "flash" && f.element == "blink (pixels)"), "{f:?}");
    let marked = |s: &S, cx: &mut Cx<S>| view(s, cx).motion_intent(MotionIntent::PULSE);
    let mut r = Run::new(Runtime::new(S::default(), marked, (600.0, 400.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.5);
    r.step();
    blink(&mut r);
    assert_eq!(flashes(r.play_and_check()), Vec::<String>::new());
}

#[test]
fn a_highlight_landing_on_a_row_that_slides_under_a_still_pointer_is_no_snap() {
    fn list(_: &(), _: &mut Cx<()>) -> El {
        let row = |k: usize| el().key(format!("row-{k}")).w_full().h(40.0).fill(oklch(0.26, 0.015, 250.0)).hover(Color::WHITE.alpha(0.06));
        let rows = col().key("rows").w_full().children((0..30).map(row));
        let board = col().key("board").w_full().h(300.0).scroll(ScrollSpec { stick_bottom: false }).child(rows);
        col().w_full().h_full().fill(oklch(0.18, 0.01, 250.0)).child(board)
    }
    let mut r = Run::new(Runtime::new((), list, (400.0, 400.0), Env::new(true, 1.0)), 120.0);
    r.rt.pointer_move(200.0, 150.0);
    r.idle(0.5);
    r.step();
    r.rt.update(|_, tx| tx.scroll_to_with("board", 0.0, 400.0, Spring::new(0.3, 0.0)));
    r.play(1.0);
    let landed = r.rec.tracks.iter().filter(|t| (1..r.rec.frames).any(|k| t.paint_at(k).zip(t.paint_at(k - 1)).is_some_and(|(p, q)| p.pointer[0] == 1.0 && q.pointer[0] == 0.0))).count();
    assert!(landed >= 1, "the highlight never lands");
    let f = r.finish();
    assert!(!f.iter().any(|f| f.detail.starts_with("fill")), "{f:?}");
}

#[test]
fn a_list_settling_its_scroll_steps_whole_pixels_and_no_region_snaps() {
    // The scroll snaps as one rounded translation, so over a glide's last fractions of a point
    // the rows step a whole pixel now and then: that's the glide, not a snap.
    fn list(_: &(), _: &mut Cx<()>) -> El {
        let shade = |k: usize| if k.is_multiple_of(2) { oklch(0.3, 0.02, 250.0) } else { oklch(0.7, 0.02, 250.0) };
        let rows = col().key("rows").w_full().children((0..60).map(|k| el().key(format!("row-{k}")).w_full().h(13.0).fill(shade(k))));
        let board = col().key("board").w_full().h(300.0).scroll(ScrollSpec { stick_bottom: false }).child(rows);
        col().w_full().h_full().fill(oklch(0.18, 0.01, 250.0)).child(board)
    }
    let mut r = Run::new(Runtime::new((), list, (400.0, 400.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.5);
    r.step();
    r.rt.update(|_, tx| tx.scroll_to_with("board", 0.0, 301.3, Spring::new(0.6, 0.0)));
    r.play(1.5);
    let f = r.finish();
    assert!(!f.iter().any(|f| f.element.ends_with("(pixels)")), "{f:#?}");
}

#[test]
fn a_tooltip_showing_after_its_rest_is_no_region_snap() {
    // Rune's own tooltip lands at once after the pointer rests, as AppKit's does, with no input
    // on that frame.
    fn button(_: &(), _: &mut Cx<()>) -> El {
        let b = el().key("b").absolute(40.0, 40.0).size(28.0, 28.0).fill(oklch(0.3, 0.02, 250.0)).help("Stop dictation ⇧⌘M");
        col().w_full().h_full().fill(oklch(0.18, 0.01, 250.0)).child(b)
    }
    let mut r = Run::new(Runtime::new((), button, (400.0, 400.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.5);
    r.step();
    r.act("point at the button", |rt| rt.pointer_move(54.0, 54.0));
    r.play(1.0);
    assert!(r.rt.help_tooltip().is_some(), "the tooltip shows");
    let f = r.finish();
    assert!(!f.iter().any(|f| f.element.ends_with("(pixels)")), "{f:#?}");
}

#[test]
fn an_icon_gliding_off_the_pixel_grid_marks_its_apron_and_shows_no_region_flash() {
    // Mid-glide an icon off the pixel grid samples a transparent texel past each edge
    // (`icon_inst`) and drops it whenever it lands on a whole pixel; the raster leaves that
    // apron out, so the icon inks the same cells either way.
    fn at(x: &f32, _: &mut Cx<f32>) -> El {
        static DOT: crate::Icon = crate::Icon { name: "test-dot", view: 16.0, body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"# };
        let dot = crate::icon(&DOT, 16.0).key("dot").color(Color::WHITE).absolute(40.0, 40.0).offset(*x, 0.0).motion(Spring::new(1.2, 0.0));
        col().w_full().h_full().fill(oklch(0.18, 0.01, 250.0)).child(dot)
    }
    let mut r = Run::new(Runtime::new(0.0, at, (200.0, 120.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.5);
    r.step();
    r.rt.update(|x, _| *x = 60.0);
    let mut aproned = false;
    for _ in 0..240 {
        r.step();
        aproned |= !r.rt.paint.icon_aprons().is_empty();
    }
    assert!(aproned, "the icon glides off the pixel grid");
    let f = r.finish();
    assert!(!f.iter().any(|f| f.element.ends_with("(pixels)")), "{f:#?}");
}

#[test]
fn words_set_in_a_field_without_a_key_are_no_region_snap() {
    // Dictation puts its words at the caret from a poll, with no key: a field's words land at
    // once, typed or not.
    fn form(s: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        let field = crate::text_input(s, crate::TextStyle::new(14.0, 400.0)).key("prompt").size(360.0, 60.0).on_edit(|s: &mut crate::TextEdit| s);
        col().w_full().h_full().padding(20.0).fill(oklch(0.18, 0.01, 250.0)).child(field)
    }
    let mut r = Run::new(Runtime::new(crate::TextEdit::new(""), form, (400.0, 120.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.5);
    r.step();
    r.rt.update(|s, _| s.insert("Can you also check the reconnect jitter?"));
    r.play(0.5);
    r.rt.update(|s, _| *s = crate::TextEdit::new(""));
    r.play(0.5);
    let f = r.finish();
    assert!(!f.iter().any(|f| f.element.ends_with("(pixels)")), "{f:#?}");
}

#[test]
fn a_press_scale_release_does_not_flash_text_on_the_settle_frame() {
    // When a releasing `press_scale` reaches `|scale - 1.0| <= 1e-5` one frame before the
    // track settles, `build` already switches the button and its centred label back to
    // `at_rest` snapping (which can centre-snap the label box by 1 px and compute `exact_off`
    // to keep the glyphs on their exact origin). `paint_content` must apply `exact_off` on
    // that frame too, rather than waiting for `ScaleMotion::Still`, or the text jumps 1 px
    // for one frame and snaps back on both CPU and GPU renders.
    use crate::{Curve, Easing, row, text};
    use crate::tok::{radius, type_};

    fn btn_view(top: &f32, _: &mut Cx<f32>) -> El {
        let accent = crate::color::hex("#3B63FB").unwrap();
        let hover = crate::color::hex("#274DEA").unwrap();
        let press = crate::color::hex("#1A34A8").unwrap();
        let btn = row().key("btn").absolute(80.0, *top).h(34.0).px(14.0).center().radius(radius::SM)
            .fill(accent).hover_fill(hover).press_fill(press)
            .press_scale(0.97)
            .press_motion(Curve::tween(0.08, Easing::EASE_OUT), Curve::tween(0.16, Easing::EASE_OUT))
            .on_press(|_: &mut f32| {})
            .child(text("Accent").font(type_::LABEL).color(Color::WHITE));
        col().w_full().h_full().fill(oklch(0.18, 0.01, 260.0)).child(btn)
    }

    // Half-pixel top so `pixel_snap::at_rest` centres the 15 px text box onto a whole pixel
    // with a -1 px `exact_off`, positioned so a 1 px downward shift crosses a 12 pt cell edge.
    let mut rt = Runtime::new(104.5f32, btn_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.set_srgb_blend(true);
    let mut run = Run::new(rt, 120.0);
    run.idle(0.1);
    run.step();
    run.act("hover", |rt| { let (x, y) = rt.find("btn").unwrap(); rt.pointer_move(x, y); });
    run.play(0.2);
    run.act("press", |rt| { let (x, y) = rt.find("btn").unwrap(); rt.pointer_down(x, y); });
    run.play(0.2);
    run.act("release", |rt| { let (x, y) = rt.find("btn").unwrap(); rt.pointer_up(x, y); });

    let mut glyph_ys = Vec::new();
    let mut saw_near_one_moving = false;
    for _ in 0..36 {
        run.step();
        let btn = run.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("btn")).unwrap();
        if (btn.scale - 1.0).abs() <= 1e-5 && btn.moving {
            saw_near_one_moving = true;
        }
        let y0 = run.rt.instances.iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Glyph))
            .expect("button label draws glyphs")
            .rect[1];
        glyph_ys.push((btn.scale, btn.moving, y0));
    }
    assert!(saw_near_one_moving, "test must exercise the |sc - 1| <= 1e-5 penultimate settle frame");
    // Every frame near rest must keep its glyph baseline within 0.25 px of the resting frame.
    let rest_y = glyph_ys.last().unwrap().2;
    for &(sc, moving, y) in glyph_ys.iter().filter(|&&(sc, _, _)| (sc - 1.0).abs() < 0.002) {
        assert!((y - rest_y).abs() < 0.25, "glyph y jumped near settle (sc={sc}, moving={moving}): {y} vs rest {rest_y}");
    }
    let findings = run.finish();
    assert!(!findings.iter().any(|f| f.element.ends_with("(pixels)")), "unexpected pixel findings: {findings:#?}");
    assert!(!findings.iter().any(|f| f.kind == "pixel-jitter"), "unexpected pixel-jitter findings: {findings:#?}");
}

#[test]
fn a_scale_anchor_popover_open_never_jitters_text_across_settle() {
    // An anchored popover opening with `Transition::scale_anchor(0.96, (0.0, 1.0))` grows smoothly
    // up and right from its bottom-left anchor to scale 1.0. Previously:
    // 1. Over the last pixel of scale (`|sc - 1| > 1e-5`, `l.near` ramping 0 -> 1), pixel
    //    snapping pulled `r` toward the grid while `exact_off` stayed zero, reversing the text's
    //    direction and then snapping back when `|sc - 1| <= 1e-5` enabled `exact_off`.
    // 2. While `presence` stayed animating after `|sc - 1| <= 1e-5`, `ScaleMotion::Moving` kept
    //    `r_origin = [0, 0]` (rounding baselines and glyph phases relative to 0 rather than the
    //    resting origin), jumping up to ±1 px when `ScaleMotion::Still` switched `r_origin` back.
    use crate::{SpringPair, TextStyle, Transition, Vec2, row, text};

    fn popover_view(open: &bool, _: &mut Cx<bool>) -> El {
        let ui = TextStyle::new(13.0, 400.0).lh(16.0);
        let ui_med = TextStyle::new(13.0, 500.0).lh(16.0);
        let elapsed = TextStyle::new(11.0, 440.0).lh(16.0);
        let chip = row().key("chip").absolute(40.4, 240.6).h(32.0).px(10.0).center_y()
            .radius(8.0).fill(oklch(0.24, 0.01, 260.0))
            .child(text("2 subagents").font(ui).color(Color::WHITE));
        let mut root = col().w_full().h_full().fill(oklch(0.14, 0.01, 260.0)).child(chip);
        if *open {
            let panel = col().key("panel").above("chip", 8.0).w(360.0).padding(4.0).radius(10.0)
                .fill(oklch(0.20, 0.01, 260.0))
                .transition(
                    Transition::asymmetric(
                        Transition::scale_anchor(0.96, Vec2::new(0.0, 1.0)),
                        Transition::identity(),
                    )
                    .springs(SpringPair::new(Spring::new(0.12, 0.0), Spring::NONE)),
                )
                .child(
                    row().key("r0").w_full().h(28.0).px(4.0).gap(6.0).center_y().hover(oklch(0.26, 0.01, 260.0))
                        .child(text("General").font(ui_med).color(Color::WHITE).w(51.34))
                        .child(text("Opus 5.5 High: red-team release").font(ui).color(oklch(0.75, 0.01, 260.0)).truncate_fade().grow(1.0).shrink().min_w(0.0))
                        .child(row().w(52.3).justify_end().center_y().child(text("12m 22s").font(elapsed).color(oklch(0.70, 0.01, 260.0)))),
                )
                .child(
                    row().key("r1").w_full().h(28.0).px(4.0).gap(6.0).center_y().hover(oklch(0.26, 0.01, 260.0))
                        .child(text("Explore").font(ui_med).color(Color::WHITE).w(51.34))
                        .child(text("Find every caller of reconnect()").font(ui).color(oklch(0.75, 0.01, 260.0)).truncate_fade().grow(1.0).shrink().min_w(0.0))
                        .child(row().w(52.3).justify_end().center_y().child(text("9m 55s").font(elapsed).color(oklch(0.70, 0.01, 260.0)))),
                );
            root = root.child(panel);
        }
        root
    }

    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let mut rt = Runtime::new(false, popover_view, (460.0, 320.0), Env::new(true, scale));
        rt.set_srgb_blend(true);
        let mut run = Run::new(rt, 60.0);
        run.idle(0.1);
        run.step();
        // Record the baseline chip glyphs so we track only the popover's glyphs.
        let chip_glyphs = run.rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count();
        run.act("open", |rt| rt.update(|open, tx| { tx.color_motion(Spring::NONE); *open = true; }));

        let mut traces: Vec<(f32, bool, Vec<[f32; 2]>)> = Vec::new();
        let mut saw_near_one_moving = false;
        let mut saw_still = false;
        for _ in 0..30 {
            run.step();
            let panel = run.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("panel")).unwrap();
            if (panel.scale - 1.0).abs() <= 1e-5 && panel.moving {
                saw_near_one_moving = true;
            }
            if !panel.moving {
                saw_still = true;
            }
            let glyphs: Vec<[f32; 2]> = run.rt.instances.iter()
                .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
                .skip(chip_glyphs)
                .map(|i| [i.rect[0], i.rect[1]])
                .collect();
            assert!(!glyphs.is_empty(), "scale={scale}: popover must draw glyphs");
            traces.push((panel.scale, panel.moving, glyphs));
        }
        assert!(saw_near_one_moving && saw_still, "scale={scale}: must exercise both |sc-1|<=1e-5 moving and settled frames");

        let rest = &traces.last().unwrap().2;
        for (fi, (sc, moving, gs)) in traces.iter().enumerate() {
            assert_eq!(gs.len(), rest.len(), "scale={scale} f={fi}: glyph count changed");
            // Monotonic growth from bottom-left (0.0, 1.0): x never moves left, y never moves down.
            if fi > 0 {
                let prev = &traces[fi - 1].2;
                for (gi, (&cur, &p)) in gs.iter().zip(prev.iter()).enumerate() {
                    assert!(
                        cur[0] >= p[0] - 0.02,
                        "scale={scale} f={fi} glyph={gi} (sc={sc}, moving={moving}) reversed left: {} -> {}",
                        p[0], cur[0],
                    );
                    assert!(
                        cur[1] <= p[1] + 0.02,
                        "scale={scale} f={fi} glyph={gi} (sc={sc}, moving={moving}) reversed down: {} -> {}",
                        p[1], cur[1],
                    );
                }
            }
            // Once within 1e-5 of scale 1.0 (both while `presence` is still animating and after
            // `ScaleMotion::Still`), every glyph must sit on its exact resting position (< 0.02 px);
            // within 1e-4, only the continuous geometric scale offset `width * |1 - sc|` may remain.
            if (sc - 1.0).abs() < 1e-4 {
                let tol = if (sc - 1.0).abs() <= 1e-5 { 0.02 } else { 0.02 + 400.0 * scale * (1.0 - sc).abs() };
                for (gi, (&cur, &r)) in gs.iter().zip(rest.iter()).enumerate() {
                    assert!(
                        (cur[0] - r[0]).abs() < tol && (cur[1] - r[1]).abs() < tol,
                        "scale={scale} f={fi} glyph={gi} (sc={sc}, moving={moving}) jumped near settle (tol={tol}): cur={cur:?} rest={r:?}",
                    );
                }
            }
        }
        let findings = run.finish();
        assert!(!findings.iter().any(|f| f.element.ends_with("(pixels)")), "scale={scale}: unexpected pixel findings: {findings:#?}");
    }
}

#[test]
fn a_centered_scale_anchor_label_does_not_jitter_and_static_scaled_scroll_stays_locked() {
    use crate::{Align, ScrollSpec, SpringPair, TextStyle, Transition, Vec2, row, text};

    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let style = TextStyle::new(13.0, 500.0).lh(15.0);
        let mut root = col().w_full().h_full().fill(oklch(0.14, 0.01, 260.0));
        if *open {
            root = root.child(
                row().key("card").absolute(60.4, 80.5).size(120.0, 34.0).center().radius(8.0)
                    .fill(oklch(0.24, 0.01, 260.0))
                    .transition(
                        Transition::scale_anchor(0.96, Vec2::new(0.5, 1.0))
                            .springs(SpringPair::new(Spring::new(0.12, 0.0), Spring::NONE)),
                    )
                    .child(text("Centered").key("centered-label").font(style).align(Align::Center).color(Color::WHITE)),
            );
        }
        root
    }

    let mut rt = Runtime::new(false, view, (260.0, 220.0), Env::new(true, 1.5));
    rt.set_srgb_blend(true);
    let mut run = Run::new(rt, 60.0);
    run.idle(0.1);
    run.step();
    run.act("open", |rt| rt.update(|open, tx| { tx.color_motion(Spring::NONE); *open = true; }));

    let mut card_pos = Vec::new();
    for _ in 0..30 {
        run.step();
        let card = run.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap();
        let g = run.rt.instances.iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Glyph))
            .expect("centered label draws glyphs");
        card_pos.push((card.scale, card.moving, [g.rect[0], g.rect[1]]));
    }
    let rest_p = card_pos.last().unwrap().2;
    for &(sc, moving, p) in card_pos.iter().filter(|&&(sc, _, _)| (sc - 1.0).abs() <= 1e-5) {
        assert!(
            (p[0] - rest_p[0]).abs() < 0.02 && (p[1] - rest_p[1]).abs() < 0.02,
            "centered label jumped near settle (sc={sc}, moving={moving}): {p:?} vs rest {rest_p:?}",
        );
    }
    let findings = run.finish();
    assert!(!findings.iter().any(|f| f.element.ends_with("(pixels)")), "unexpected pixel findings: {findings:#?}");

    // Static El::scale(1.5) with a scrolled list keeps glyph-to-row offset constant.
    fn scaled_scroll(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(13.0, 400.0).lh(16.0);
        let mut list = col().w_full();
        for k in 0..20 {
            list = list.child(
                row().key(format!("r{k}")).w_full().h(28.0).px(8.0).center_y().fill(oklch(0.22, 0.01, 260.0))
                    .child(text(format!("Row {k}")).font(style).color(Color::WHITE)),
            );
        }
        col().w_full().h_full().fill(oklch(0.14, 0.01, 260.0)).child(
            col().key("zoomed").absolute(20.0, 20.0).size(180.0, 140.0).scale(1.5)
                .child(col().key("sc").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list)),
        )
    }

    let mut rt = Runtime::new((), scaled_scroll, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut offsets = Vec::new();
    for step in 0..8 {
        rt.wheel(100.0, 100.0, -3.7);
        rt.frame((step + 1) as f64 * (1.0 / 60.0));
        let row_y = rt.instances.iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.rect[2] > 100.0 && i.rect[3] > 35.0 && i.rect[3] < 50.0 && i.rect[1] > 40.0)
            .expect("visible scaled row rect")
            .rect[1];
        let glyph_y = rt.instances.iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Glyph) && i.rect[1] >= row_y && i.rect[1] < row_y + 42.0)
            .expect("visible scaled row glyph")
            .rect[1];
        offsets.push(glyph_y - row_y);
    }
    let min = offsets.iter().copied().fold(f32::INFINITY, f32::min);
    let max = offsets.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    assert!(max - min <= 1.01, "static scaled scroll drifted glyph against row: {offsets:?}");

    // Dropdown popover with monochrome icons, checkmarks, dividers, shapes and text labels
    // (like Settings > Preferences) must keep every icon, shape and glyph locked across settle.
    static MENU_ICON: crate::Icon = crate::Icon { name: "menu-item", view: 16.0, body: r#"<path d="M2 4h12M2 8h12M2 12h12" stroke="currentColor" stroke-width="1.5"/>"# };
    static CHECK_ICON: crate::Icon = crate::Icon { name: "menu-check", view: 16.0, body: r#"<path d="M3 8l3 3 7-7" stroke="currentColor" stroke-width="1.5" fill="none"/>"# };
    fn menu_view(open: &bool, _: &mut Cx<bool>) -> El {
        let ui = TextStyle::new(13.0, 500.0).lh(16.0);
        let trigger = row().key("trigger").absolute(140.3, 20.6).size(110.0, 28.0).center_y().px(10.0)
            .fill(oklch(0.22, 0.01, 260.0)).child(text("Preferences").font(ui).color(Color::WHITE));
        let mut root = col().w_full().h_full().fill(oklch(0.14, 0.01, 260.0)).child(trigger);
        if *open {
            let mut menu = col().key("menu").anchored("trigger", crate::Side::Bottom, Align::End, 6.0).w(200.0).padding(4.0).radius(10.0)
                .fill(oklch(0.20, 0.01, 260.0))
                .transition(
                    Transition::asymmetric(
                        Transition::scale_anchor(0.96, Vec2::new(1.0, 0.0)),
                        Transition::identity(),
                    )
                    .springs(SpringPair::new(Spring::new(0.12, 0.0), Spring::NONE)),
                );
            for (k, name) in ["Preferences", "Appearance", "Notifications", "Providers", "Models"].iter().enumerate() {
                if k == 3 {
                    menu = menu.child(el().w_full().h(1.0).hairline().fill(oklch(0.35, 0.01, 260.0)));
                }
                let mut r = row().key(format!("m{k}")).w_full().h(28.0).px(8.0).gap(8.0).center_y()
                    .hover(oklch(0.26, 0.01, 260.0))
                    .child(crate::icon(&MENU_ICON, 15.0).color(Color::WHITE))
                    .child(text(*name).font(ui).color(Color::WHITE).grow(1.0));
                if k == 0 {
                    r = r.child(crate::icon(&CHECK_ICON, 14.0).color(Color::WHITE));
                }
                menu = menu.child(r);
            }
            root = root.child(menu);
        }
        root
    }
    for scale in [1.0f32, 1.5, 2.0] {
        let mut rt = Runtime::new(false, menu_view, (300.0, 260.0), Env::new(true, scale));
        rt.set_srgb_blend(true);
        let mut run = Run::new(rt, 60.0);
        run.idle(0.1);
        run.step();
        let base_glyphs = run.rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count();
        run.act("open menu", |rt| rt.update(|open, tx| { tx.color_motion(Spring::NONE); *open = true; }));
        let mut frames = Vec::new();
        for _ in 0..30 {
            run.step();
            let menu = run.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("menu")).unwrap();
            let aprons = run.rt.paint.icon_aprons();
            let items: Vec<[f32; 4]> = run.rt.instances.iter()
                .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
                .skip(base_glyphs)
                .map(|i| {
                    // Off-grid/scaled icons carry a 1-texel transparent filtering apron (`icon_inst`)
                    // that drops within 1/512 px of the grid; strip it to track the drawn ink rect.
                    if i.uv[2] > 2.0 && i.uv[3] > 2.0 && aprons.contains(&crate::runtime::apron_key(i)) {
                        let (tx, ty) = (i.rect[2] / i.uv[2], i.rect[3] / i.uv[3]);
                        [i.rect[0] + tx, i.rect[1] + ty, i.rect[2] - 2.0 * tx, i.rect[3] - 2.0 * ty]
                    } else {
                        i.rect
                    }
                })
                .collect();
            frames.push((menu.scale, menu.moving, items));
        }
        let rest = &frames.last().unwrap().2;
        for (fi, (sc, moving, items)) in frames.iter().enumerate() {
            assert_eq!(items.len(), rest.len(), "scale={scale} f={fi}: icon/glyph count changed");
            if fi > 0 {
                let prev = &frames[fi - 1].2;
                for (ii, (&cur, &p)) in items.iter().zip(prev.iter()).enumerate() {
                    // Growing down and left from top-right anchor (1.0, 0.0): x never reverses right, y never reverses up.
                    assert!(cur[0] <= p[0] + 0.05, "scale={scale} f={fi} item={ii} reversed right: {} -> {}", p[0], cur[0]);
                    assert!(cur[1] >= p[1] - 0.05, "scale={scale} f={fi} item={ii} reversed up: {} -> {}", p[1], cur[1]);
                }
            }
            if (sc - 1.0).abs() <= 1e-5 {
                for (ii, (&cur, &r)) in items.iter().zip(rest.iter()).enumerate() {
                    assert!(
                        (cur[0] - r[0]).abs() < 0.02 && (cur[1] - r[1]).abs() < 0.02
                            && (cur[2] - r[2]).abs() < 0.02 && (cur[3] - r[3]).abs() < 0.02,
                        "scale={scale} f={fi} item={ii} (sc={sc}, moving={moving}) jumped at settle: cur={cur:?} rest={r:?}",
                    );
                }
            }
        }
        let findings = run.finish();
        assert!(!findings.iter().any(|f| f.element.ends_with("(pixels)")), "scale={scale}: menu pixel findings: {findings:#?}");
    }
}

trait PlayAndCheck {
    fn play_and_check(&mut self) -> Vec<Finding>;
}

impl PlayAndCheck for Run<S> {
    fn play_and_check(&mut self) -> Vec<Finding> {
        self.play(1.0);
        self.finish()
    }
}

