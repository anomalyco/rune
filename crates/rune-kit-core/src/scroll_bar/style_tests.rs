use std::sync::atomic::{AtomicUsize, Ordering};

use rune::SystemContrast;
use rune::color::hex;

use super::tests::{frames, info, rect};
use super::*;

fn wcag(a: Color, b: Color) -> f32 {
    let (la, lb) = (a.luminance(), b.luminance());
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn c(code: &str) -> Color {
    hex(code).unwrap()
}

fn sample_contrast() -> SystemContrast {
    // Distinct linear sRGB colours for every slot so mappings cannot collide by accident.
    SystemContrast {
        window: c("#101010"),
        text: c("#f0f0f0"),
        highlight: c("#8ee3f0"),
        highlight_text: c("#263b50"),
        disabled: c("#a6a6a6"),
        button: c("#181818"),
        button_text: c("#ffffff"),
        link: c("#75e9fc"),
    }
}

fn scroll_view_with(style: ScrollBarStyle, dir: rune::Direction, horizontal: bool) -> El {
    let viewport = if horizontal {
        rune::row()
            .key("scroll")
            .w_full()
            .h(100.0)
            .scroll_x()
            .child(el().key("wide").w(600.0).h(100.0))
            .scroll_bar_styled(style)
    } else {
        col()
            .key("scroll")
            .w_full()
            .h(100.0)
            .scroll(rune::ScrollSpec { stick_bottom: false })
            .child(col().children((0..20usize).map(|i| el().key(format!("row{i}")).w_full().h(20.0))))
            .scroll_bar_styled(style)
    };
    col().size(200.0, 100.0).dir(dir).child(viewport)
}

fn v_ltr_view(style: &ScrollBarStyle, _: &mut rune::Cx<ScrollBarStyle>) -> El {
    scroll_view_with(*style, rune::Direction::Ltr, false)
}

fn oriented_view(cfg: &(ScrollBarStyle, rune::Direction, bool), _: &mut rune::Cx<(ScrollBarStyle, rune::Direction, bool)>) -> El {
    scroll_view_with(cfg.0, cfg.1, cfg.2)
}

#[test]
fn presets_keep_new_fields_unset_by_default() {
    let k = Kit::neutral(true);
    assert_eq!(k.forced, None);
    for style in [
        ScrollBarStyle::from_kit(&k),
        ScrollBarStyle::scroll_view(&k),
        ScrollBarStyle::native(k.c.border_muted, k.c.border_strong),
        ScrollBarStyle::menu_scroll(k.c.border_muted, k.c.border_strong),
        ScrollBarStyle::windows(&k),
    ] {
        assert_eq!(style.thumb_press, None);
        assert_eq!(style.track_border, None);
        assert_eq!(style.track.min_thumb_ratio, 0.0);
    }
    let w = ScrollBarStyle::windows(&k);
    let arrows = w.arrows.expect("windows preset has end arrows");
    assert_eq!(arrows.ink, k.c.icon_muted);
    assert_eq!(arrows.ink_hover, k.c.icon_base);
    assert_eq!(arrows.ink_press, None);
    assert_eq!(arrows.hover, k.c.hover);
    assert_eq!(arrows.press, k.c.pressed);

    let mut rt = rune::Runtime::new(w, v_ltr_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    frames(&mut rt, 2);
    assert_eq!(info(&rt, "scroll-bar").border_color, None);

    // Without thumb_press, holding the thumb keeps thumb_hover.
    rt.pointer_move(191.0, 24.0);
    rt.pointer_down(191.0, 24.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, k.c.icon_base);
    rt.pointer_up(191.0, 24.0);
}

#[test]
fn thumb_press_colors_only_active_thumb_drag_and_commits_zero_views() {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    fn counted_view(style: &ScrollBarStyle, _: &mut rune::Cx<ScrollBarStyle>) -> El {
        RUNS.fetch_add(1, Ordering::Relaxed);
        scroll_view_with(*style, rune::Direction::Ltr, false)
    }

    let k = Kit::neutral(true);
    let rest = c("#445566");
    let hover = c("#6688aa");
    let press = c("#ff3366");
    let style = ScrollBarStyle::windows(&k)
        .thumb(rest)
        .thumb_hover(hover)
        .thumb_press(press);

    RUNS.store(0, Ordering::Relaxed);
    let mut rt = rune::Runtime::new(style, counted_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.check_live_only(false);
    frames(&mut rt, 2);
    let (runs, generation) = (RUNS.load(Ordering::Relaxed), rune::commit_generation());

    // Rest state.
    assert_eq!(info(&rt, "thumb").fill, rest);

    // Hover over thumb (y in 17..=34, x in 183..=200).
    rt.pointer_move(191.0, 24.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, hover);

    // Press and hold thumb -> thumb_press.
    rt.pointer_down(191.0, 24.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, press);

    // Drag laterally outside the strip while holding -> stays thumb_press.
    rt.pointer_move(60.0, 40.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, press);

    // Release while pointer is away -> back to rest colour.
    rt.pointer_up(60.0, 40.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, rest);

    // Press thumb and release while still over it -> returns to thumb_hover.
    let thumb_r = rect(&rt, "thumb");
    let ty = thumb_r[1] + thumb_r[3] * 0.5;
    rt.pointer_move(191.0, ty);
    frames(&mut rt, 30);
    rt.pointer_down(191.0, ty);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, press);
    rt.pointer_up(191.0, ty);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, hover);

    // Holding an arrow button leaves thumb at rest, not thumb_press.
    rt.pointer_move(191.0, 91.0);
    rt.pointer_down(191.0, 91.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, rest);
    rt.pointer_up(191.0, 91.0);
    frames(&mut rt, 2);

    // Holding the empty track (BarPress::Pages) leaves Windows thumb at rest.
    assert!(rect(&rt, "thumb")[1] > 20.0, "thumb moved down after drag + arrow hold");
    rt.pointer_move(191.0, 20.0);
    rt.pointer_down(191.0, 20.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, rest);
    rt.pointer_up(191.0, 20.0);
    frames(&mut rt, 2);

    // Shift+click jump grabs the thumb immediately and displays thumb_press while held.
    assert!(rect(&rt, "thumb")[1] + rect(&rt, "thumb")[3] < 74.0, "y=74 is empty track below thumb");
    rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods { shift: true, ..Default::default() }));
    rt.pointer_move(191.0, 74.0);
    rt.pointer_down(191.0, 74.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, press);
    rt.pointer_up(191.0, 74.0);
    rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::default()));
    frames(&mut rt, 10);

    assert_eq!((RUNS.load(Ordering::Relaxed), rune::commit_generation()), (runs, generation), "zero view commits");
    assert!(rt.live_only_warnings().is_empty(), "{:#?}", rt.live_only_warnings());

    // Non-arrow preset also honours thumb_press on drag while keeping thumb_hover on track paging.
    let kit_style = ScrollBarStyle::from_kit(&k)
        .always_visible()
        .thumb(rest)
        .thumb_hover(hover)
        .thumb_press(press);
    let mut kit_rt = rune::Runtime::new(kit_style, v_ltr_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    frames(&mut kit_rt, 2);
    kit_rt.pointer_move(193.0, 10.0);
    kit_rt.pointer_down(193.0, 10.0);
    frames(&mut kit_rt, 30);
    assert_eq!(info(&kit_rt, "thumb").fill, press);
    kit_rt.pointer_up(193.0, 10.0);
    frames(&mut kit_rt, 30);
    assert_eq!(info(&kit_rt, "thumb").fill, hover);
    kit_rt.pointer_move(193.0, 80.0);
    kit_rt.pointer_down(193.0, 80.0);
    frames(&mut kit_rt, 30);
    assert_eq!(info(&kit_rt, "thumb").fill, hover, "paging track stays thumb_hover, not thumb_press");
    kit_rt.pointer_up(193.0, 80.0);
}

#[test]
fn arrow_builders_override_colors_and_are_noop_without_arrows() {
    let k = Kit::neutral(true);
    let ink = c("#112233");
    let ink_hover = c("#22cc88");
    let ink_press = c("#ffee00");
    let hover = c("#334455");
    let press = c("#aa1122");

    // Non-arrow styles ignore arrow_* builders cleanly.
    let plain = ScrollBarStyle::from_kit(&k)
        .arrow_ink(ink)
        .arrow_ink_hover(ink_hover)
        .arrow_ink_press(ink_press)
        .arrow_hover(hover)
        .arrow_press(press);
    assert_eq!(plain.arrows, None);

    // Without arrow_ink_press, pressed arrows inherit arrow_ink_hover.
    let fallback_style = ScrollBarStyle::windows(&k)
        .arrow_ink(ink)
        .arrow_ink_hover(ink_hover)
        .arrow_hover(hover)
        .arrow_press(press);
    let mut rt_fallback = rune::Runtime::new(fallback_style, v_ltr_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    frames(&mut rt_fallback, 2);
    assert_eq!(info(&rt_fallback, "arrow-start").text_color, Some(ink));
    assert_eq!(info(&rt_fallback, "arrow-end").text_color, Some(ink));

    rt_fallback.pointer_move(191.0, 91.0);
    frames(&mut rt_fallback, 30);
    assert_eq!(info(&rt_fallback, "arrow-end").fill, hover);
    assert_eq!(info(&rt_fallback, "arrow-end").text_color, Some(ink_hover));
    assert_eq!(info(&rt_fallback, "arrow-start").fill, Color::TRANSPARENT);
    assert_eq!(info(&rt_fallback, "arrow-start").text_color, Some(ink));

    rt_fallback.pointer_down(191.0, 91.0);
    frames(&mut rt_fallback, 30);
    assert_eq!(info(&rt_fallback, "arrow-end").fill, press);
    assert_eq!(info(&rt_fallback, "arrow-end").text_color, Some(ink_hover));
    rt_fallback.pointer_up(191.0, 91.0);

    // With explicit arrow_ink_press, pressed arrow uses ink_press while hovered arrow uses ink_hover.
    let press_ink_style = fallback_style.arrow_ink_press(ink_press);
    let mut rt_press_ink = rune::Runtime::new(press_ink_style, v_ltr_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    frames(&mut rt_press_ink, 2);
    rt_press_ink.pointer_move(191.0, 8.0);
    frames(&mut rt_press_ink, 30);
    assert_eq!(info(&rt_press_ink, "arrow-start").fill, hover);
    assert_eq!(info(&rt_press_ink, "arrow-start").text_color, Some(ink_hover));

    rt_press_ink.pointer_down(191.0, 8.0);
    frames(&mut rt_press_ink, 30);
    assert_eq!(info(&rt_press_ink, "arrow-start").fill, press);
    assert_eq!(info(&rt_press_ink, "arrow-start").text_color, Some(ink_press));
    assert_eq!(info(&rt_press_ink, "arrow-end").fill, Color::TRANSPARENT);
    assert_eq!(info(&rt_press_ink, "arrow-end").text_color, Some(ink));
    rt_press_ink.pointer_up(191.0, 8.0);
    frames(&mut rt_press_ink, 30);
    assert_eq!(info(&rt_press_ink, "arrow-start").fill, hover);
    assert_eq!(info(&rt_press_ink, "arrow-start").text_color, Some(ink_hover));
}

#[test]
fn track_border_sets_clears_and_preserves_strip_width() {
    let k = Kit::neutral(true);
    let border = c("#cc9900");

    let styled = ScrollBarStyle::windows(&k).track_border(1.5, border);
    assert_eq!(styled.track_border, Some((1.5, border)));
    assert_eq!(styled.strip(), WINDOWS_STRIP, "inner border must not widen strip");

    // Non-positive and non-finite widths clear the border.
    for invalid in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(styled.track_border(invalid, border).track_border, None);
    }

    // Vertical LTR, vertical RTL, and horizontal (chained after track_border) all carry border_color.
    for (dir, horiz) in [
        (rune::Direction::Ltr, false),
        (rune::Direction::Rtl, false),
        (rune::Direction::Ltr, true),
    ] {
        let mut s = ScrollBarStyle::windows(&k).track_border(1.0, border);
        if horiz {
            s = s.horizontal();
        }
        let mut rt = rune::Runtime::new((s, dir, horiz), oriented_view, (200.0, 100.0), rune::Env::new(true, 1.0));
        frames(&mut rt, 2);
        let bar = info(&rt, "scroll-bar");
        assert_eq!(bar.border_color, Some(border));
        let thick = if horiz { bar.rect[3] } else { bar.rect[2] };
        assert_eq!(thick, WINDOWS_STRIP);
    }

    // Two-axis scroll_bars_xy_styled shares track_border on both vertical and horizontal tracks.
    fn xy_view(style: &ScrollBarStyle, _: &mut rune::Cx<ScrollBarStyle>) -> El {
        col().size(200.0, 120.0).child(
            col()
                .key("scroll")
                .w_full()
                .h(120.0)
                .scroll_xy()
                .child(el().key("canvas").size(800.0, 600.0))
                .scroll_bars_xy_styled(*style, style.horizontal()),
        )
    }
    let xy_style = ScrollBarStyle::windows(&k).track_border(1.0, border);
    let mut xy_rt = rune::Runtime::new(xy_style, xy_view, (200.0, 120.0), rune::Env::new(true, 1.0));
    frames(&mut xy_rt, 2);
    assert_eq!(info(&xy_rt, "scroll-bar").border_color, Some(border));
    assert_eq!(info(&xy_rt, "scroll-bar-x").border_color, Some(border));

    // Clearing the border removes border_color from the element.
    let cleared = ScrollBarStyle::windows(&k)
        .track_border(1.0, border)
        .track_border(0.0, border);
    let mut rt_cleared = rune::Runtime::new(cleared, v_ltr_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    frames(&mut rt_cleared, 2);
    assert_eq!(info(&rt_cleared, "scroll-bar").border_color, None);
}

#[test]
fn system_contrast_maps_all_slots_allows_overrides_and_toggles_live() {
    let k = Kit::neutral(true);
    let sc = sample_contrast();

    // `None` is a strict no-op.
    let base = ScrollBarStyle::windows(&k);
    assert_eq!(base.system_contrast(None), base);

    // `Some(sc)` overrides prior custom track_hover, thumb_press, and arrow colours.
    let adapted = base
        .track_hover(c("#ff00ff"))
        .thumb_press(c("#00ff00"))
        .arrow_press(c("#ff0000"))
        .system_contrast(Some(sc));
    assert_eq!(adapted.track_fill, Some(sc.window));
    assert_eq!(adapted.track_hover, None);
    assert_eq!(adapted.track_border, Some((1.0, sc.button_text)));
    assert_eq!(adapted.thumb, sc.button_text);
    assert_eq!(adapted.thumb_hover, sc.highlight);
    assert_eq!(adapted.thumb_press, Some(sc.highlight));
    let arrows = adapted.arrows.expect("windows arrows retained");
    assert_eq!(arrows.ink, sc.button_text);
    assert_eq!(arrows.ink_hover, sc.highlight_text);
    assert_eq!(arrows.ink_press, Some(sc.button));
    assert_eq!(arrows.hover, sc.highlight);
    assert_eq!(arrows.press, sc.button_text);

    // Individual overrides chained after system_contrast win.
    let custom_press = c("#ffaa00");
    let overridden = adapted.thumb_press(custom_press).track_border(2.0, sc.link);
    assert_eq!(overridden.thumb_press, Some(custom_press));
    assert_eq!(overridden.track_border, Some((2.0, sc.link)));

    // Non-arrow preset adapts thumb/track/border without creating arrows.
    let kit_hc = ScrollBarStyle::from_kit(&k).system_contrast(Some(sc));
    assert_eq!(kit_hc.arrows, None);
    assert_eq!(kit_hc.track_fill, Some(sc.window));
    assert_eq!(kit_hc.track_border, Some((1.0, sc.button_text)));
    assert_eq!(kit_hc.thumb, sc.button_text);
    assert_eq!(kit_hc.thumb_hover, sc.highlight);
    assert_eq!(kit_hc.thumb_press, Some(sc.highlight));

    // Live toggle via Runtime::set_system_contrast(Some -> None) updates track, border, thumb, and arrows.
    fn contrast_view(_: &(), cx: &mut rune::Cx<()>) -> El {
        let k = Kit::neutral(true);
        let style = ScrollBarStyle::windows(&k).system_contrast(cx.system_contrast());
        scroll_view_with(style, rune::Direction::Ltr, false)
    }
    let mut rt = rune::Runtime::new((), contrast_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    frames(&mut rt, 2);
    assert_eq!(info(&rt, "scroll-bar").fill, k.c.layer_02);
    assert_eq!(info(&rt, "scroll-bar").border_color, None);
    assert_eq!(info(&rt, "thumb").fill, k.c.icon_muted);

    // Enable system contrast live.
    rt.set_system_contrast(Some(sc));
    frames(&mut rt, 2);
    assert_eq!(info(&rt, "scroll-bar").fill, sc.window);
    assert_eq!(info(&rt, "scroll-bar").border_color, Some(sc.button_text));
    assert_eq!(info(&rt, "thumb").fill, sc.button_text);
    assert_eq!(info(&rt, "arrow-start").text_color, Some(sc.button_text));

    // Hover and press bottom arrow under forced colours.
    rt.pointer_move(191.0, 91.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "scroll-bar").fill, sc.window, "track stays flat Canvas on hover");
    assert_eq!(info(&rt, "arrow-end").fill, sc.highlight);
    assert_eq!(info(&rt, "arrow-end").text_color, Some(sc.highlight_text));

    rt.pointer_down(191.0, 91.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "arrow-end").fill, sc.button_text);
    assert_eq!(info(&rt, "arrow-end").text_color, Some(sc.button));
    rt.pointer_up(191.0, 91.0);
    frames(&mut rt, 2);

    // Hover and press thumb under forced colours.
    let thumb_r = rect(&rt, "thumb");
    let ty = thumb_r[1] + thumb_r[3] * 0.5;
    rt.pointer_move(191.0, ty);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, sc.highlight);
    rt.pointer_down(191.0, ty);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, sc.highlight);

    // Disable system contrast while still dragging thumb: snaps back to standard kit colours.
    rt.set_system_contrast(None);
    frames(&mut rt, 2);
    assert_eq!(info(&rt, "scroll-bar").fill, k.c.layer_02);
    assert_eq!(info(&rt, "scroll-bar").border_color, None);
    assert_eq!(info(&rt, "thumb").fill, k.c.icon_base);
    rt.pointer_up(191.0, ty);
    rt.pointer_move(10.0, 10.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "thumb").fill, k.c.icon_muted);
}

#[test]
fn windows_preset_adapts_automatically_to_kit_forced_highlight() {
    let mut k = Kit::neutral(true);
    let highlight = c("#8ee3f0");
    k.forced = Some(highlight);

    let style = ScrollBarStyle::windows(&k);
    assert_eq!(style.track_fill, Some(k.c.bg_base));
    assert_eq!(style.track_border, Some((1.0, k.c.text_base)));
    assert_eq!(style.thumb, k.c.text_base);
    assert_eq!(style.thumb_hover, highlight);
    assert_eq!(style.thumb_press, Some(highlight));
    let arrows = style.arrows.expect("windows arrows present");
    assert_eq!(arrows.ink, k.c.text_base);
    assert_eq!(arrows.ink_hover, k.c.text_contrast);
    assert_eq!(arrows.ink_press, Some(k.c.bg_base));
    assert_eq!(arrows.hover, highlight);
    assert_eq!(arrows.press, k.c.text_base);

    // Explicit SystemContrast overrides Kit::forced with full system colours.
    let sc = sample_contrast();
    let full = style.system_contrast(Some(sc));
    assert_eq!(full.track_fill, Some(sc.window));
    assert_eq!(full.arrows.unwrap().ink_hover, sc.highlight_text);
    assert_eq!(full.arrows.unwrap().ink_press, Some(sc.button));
}

#[test]
fn windows11_contrast_themes_maintain_high_contrast_ratios() {
    let k = Kit::neutral(true);
    // Matches Rune's built-in RUNE_CONTRAST presets (Aquatic, Desert, Dusk, Night Sky).
    let themes = [
        ("aquatic", "#202020", "#ffffff", "#8ee3f0", "#263b50", "#a6a6a6", "#75e9fc"),
        ("desert", "#fffaef", "#3d3d3d", "#903909", "#fff5e3", "#6d6d6d", "#1c5e75"),
        ("dusk", "#2d3236", "#ffffff", "#a1bfde", "#212d3b", "#a6a6a6", "#70ebde"),
        ("night-sky", "#000000", "#ffffff", "#d6b4fd", "#2b2b2b", "#a6a6a6", "#8080ff"),
    ];
    for (name, window, text, highlight, highlight_text, disabled, link) in themes {
        let (window, text) = (c(window), c(text));
        let sc = SystemContrast {
            window,
            text,
            highlight: c(highlight),
            highlight_text: c(highlight_text),
            disabled: c(disabled),
            button: window,
            button_text: text,
            link: c(link),
        };
        let s = ScrollBarStyle::windows(&k).system_contrast(Some(sc));
        let track = s.track_fill.unwrap();
        let border = s.track_border.unwrap().1;
        let a = s.arrows.unwrap();

        assert!(wcag(track, s.thumb) >= 4.5, "{name}: thumb on track");
        assert!(wcag(track, s.thumb_hover) >= 4.5, "{name}: thumb_hover on track");
        assert!(wcag(track, s.thumb_press.unwrap()) >= 4.5, "{name}: thumb_press on track");
        assert!(wcag(track, border) >= 4.5, "{name}: border on track");
        assert!(wcag(track, a.ink) >= 4.5, "{name}: arrow rest ink on track");
        assert!(wcag(a.hover, a.ink_hover) >= 4.5, "{name}: arrow hover ink on hover fill");
        assert!(wcag(a.press, a.ink_press.unwrap()) >= 4.5, "{name}: arrow press ink on press fill");
    }
}

#[test]
fn hold_fade_and_min_thumb_ratio_builders_sanitize_and_resolve_timings() {
    use std::time::Duration;

    use rune::{Anim, AnimExt, Curve, Decay, Easing, Spring, SpringPair};

    let k = Kit::neutral(true);
    let base = ScrollBarStyle::from_kit(&k);
    assert_eq!(base.track.hold, HOLD);
    assert_eq!(base.track.fade_tail(), FADE_TAIL);
    assert_eq!(base.reveal_hit_delay(), REVEAL_HIT_DELAY);

    // Custom hold duration, including zero.
    assert_eq!(base.hold(Duration::from_millis(1200)).track.hold, Duration::from_millis(1200));
    assert_eq!(base.hold(Duration::ZERO).track.hold, Duration::ZERO);

    // `.fade(...)` accepts Anim, Curve, Spring, and SpringPair (`Into<Anim>`).
    let pair = SpringPair::new(Spring::new(0.10, 0.0), Spring::new(0.20, 0.0));
    let from_pair = base.fade(pair, Curve::tween(0.20, Easing::EASE));
    assert_eq!(from_pair.track.enter, Anim::from(pair));
    assert_eq!(from_pair.track.leave, Anim::from(Curve::tween(0.20, Easing::EASE)));

    // `Track::fade_tail()` across instant, tween, spring, decay, and delayed animations.
    for instant in [
        Anim::INSTANT,
        Anim::from(Spring::NONE),
        Anim::new(Curve::Spring(Spring::NONE)),
        Anim::new(Curve::tween(0.0, Easing::Linear)),
        Anim::new(Curve::tween(-0.25, Easing::EASE)),
        Anim::new(Curve::tween(f32::NAN, Easing::Linear)),
    ] {
        let s = base.fade(instant, instant);
        assert_eq!(s.track.fade_tail(), 0.0, "instant leave has zero fade_tail: {instant:?}");
        assert_eq!(s.reveal_hit_delay(), 0.0, "instant enter has zero reveal_hit_delay: {instant:?}");
    }

    assert!((base.fade(Anim::INSTANT, Curve::tween(0.20, Easing::EASE)).track.fade_tail() - 0.20).abs() < 1e-6);
    // Positive leave delay folds into effective_hold() (order-independent with `.hold()`) and
    // clears leave.delay so Live::pulse and fade_tail() stay 100% aligned.
    let delayed_leave = base
        .hold(Duration::from_millis(200))
        .fade(Anim::INSTANT, Curve::tween(0.20, Easing::EASE).delay(0.10));
    assert_eq!(delayed_leave.track.leave.delay, 0.0);
    assert!((delayed_leave.track.effective_hold().as_secs_f64() - 0.30).abs() < 1e-5);
    assert!((delayed_leave.track.fade_tail() - 0.20).abs() < 1e-6);
    let reversed_order = base
        .fade(Anim::INSTANT, Curve::tween(0.20, Easing::EASE).delay(0.10))
        .hold(Duration::from_millis(200));
    assert_eq!(reversed_order.track.effective_hold(), delayed_leave.track.effective_hold());

    let delayed_instant = base.hold(Duration::ZERO).fade(Anim::INSTANT, Anim::INSTANT.delay(0.15));
    assert!((delayed_instant.track.effective_hold().as_secs_f64() - 0.15).abs() < 1e-5);
    assert_eq!(delayed_instant.track.fade_tail(), 0.0);
    let delayed_spring_none =
        base.hold(Duration::ZERO).fade(Anim::INSTANT, Anim::new(Curve::Spring(Spring::NONE)).delay(0.15));
    assert!((delayed_spring_none.track.effective_hold().as_secs_f64() - 0.15).abs() < 1e-5);
    assert_eq!(delayed_spring_none.track.fade_tail(), 0.0);

    assert_eq!(base.fade(Anim::INSTANT, Spring::new(0.14, 0.0)).track.fade_tail(), FADE_TAIL);
    assert_eq!(base.fade(Anim::INSTANT, Spring::new(0.28, 0.0)).track.fade_tail(), FADE_TAIL);
    assert!((base.fade(Anim::INSTANT, Spring::new(0.50, 0.0)).track.fade_tail() - 0.625).abs() < 1e-6);

    // Non-converging `Curve::Decay` normalizes to `Curve::Instant` for both enter and leave.
    let decayed = base.fade(Curve::Decay(Decay::IOS_NORMAL), Curve::Decay(Decay { rate: 4.0 }));
    assert_eq!(decayed.track.enter.curve, Curve::Instant);
    assert_eq!(decayed.track.leave.curve, Curve::Instant);
    assert_eq!(decayed.track.fade_tail(), 0.0);
    assert_eq!(decayed.reveal_hit_delay(), 0.0);

    // `reveal_hit_delay()` caps at REVEAL_HIT_DELAY, tracks shorter enter curves, and strips enter delay.
    assert!((base.fade(Curve::tween(0.06, Easing::Linear), Anim::INSTANT).reveal_hit_delay() - 0.06).abs() < 1e-6);
    assert_eq!(base.fade(Curve::tween(0.25, Easing::EASE), Anim::INSTANT).reveal_hit_delay(), REVEAL_HIT_DELAY);
    let delayed_enter = base.fade(Anim::INSTANT.delay(0.05), Anim::INSTANT);
    assert_eq!(delayed_enter.track.enter.delay, 0.0);
    assert_eq!(delayed_enter.reveal_hit_delay(), 0.0);
    assert!(
        (base.fade(Curve::tween(0.04, Easing::Linear).delay(0.05), Anim::INSTANT).reveal_hit_delay() - 0.04).abs()
            < 1e-6
    );
    assert!((base.fade(Spring::new(0.08, 0.0), Anim::INSTANT).reveal_hit_delay() - 0.08).abs() < 1e-6);

    // `min_thumb_ratio(...)` sanitizes non-finite values to 0.0, clamps finite values to 0.0..=1.0,
    // and composes with `min_thumb(...)` via max.
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(base.min_thumb_ratio(invalid).track.min_thumb_ratio, 0.0);
    }
    assert_eq!(base.min_thumb_ratio(-0.5).track.min_thumb_ratio, 0.0);
    assert_eq!(base.min_thumb_ratio(1.5).track.min_thumb_ratio, 1.0);
    let ratio_style = base.min_thumb(20.0).min_thumb_ratio(0.25);
    assert_eq!(ratio_style.track.min_thumb_for(40.0), 20.0, "min_thumb wins on short tracks");
    assert_eq!(ratio_style.track.min_thumb_for(200.0), 50.0, "min_thumb_ratio wins on long tracks");
    assert_eq!(ratio_style.track.min_thumb_for(-10.0), 20.0, "negative track_len clamps to 0");

    // End-to-end runtime thumb length and drag mapping under min_thumb_ratio.
    let live_style = ScrollBarStyle::from_kit(&k).always_visible().min_thumb(20.0).min_thumb_ratio(0.5);
    let mut rt = rune::Runtime::new(live_style, v_ltr_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    frames(&mut rt, 2);
    // Viewport 100 pt, inset 2 pt -> track_len = 96 pt -> min_thumb_for(96) = 48 pt.
    let tr = rect(&rt, "thumb");
    assert!((tr[3] - 48.0).abs() < 1e-3, "thumb height should equal 50% of 96 pt track: {tr:?}");
    let (tx, ty) = (tr[0] + tr[2] * 0.5, tr[1] + tr[3] * 0.5);
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx, ty + 48.0);
    frames(&mut rt, 2);
    rt.pointer_up(tx, ty + 48.0);
    frames(&mut rt, 2);
    let es = rt.elements();
    let vp = es.iter().position(|e| e.key.as_deref() == Some("scroll")).expect("scroll");
    let scrolled = es.iter().find(|c| c.parent == Some(vp)).expect("scroller child").scrolled[1];
    assert!((scrolled - 300.0).abs() < 0.5, "full drag along ratio-sized thumb reaches max scroll (300): {scrolled}");
}

#[test]
fn non_finite_style_metrics_and_visibility_clocks_are_guarded() {
    use std::time::Duration;

    use rune::Anim;

    use super::visibility::{BarState, Effect, Event, Follow, Glide, Opacity, Phase, step};

    let k = Kit::neutral(true);
    let base = ScrollBarStyle::from_kit(&k);

    let max_delay = base.fade(Anim::INSTANT, Anim { delay: f32::MAX, ..Anim::INSTANT });
    assert_eq!(max_delay.track.leave_delay, Duration::MAX);
    assert_eq!(max_delay.track.effective_hold(), Duration::MAX);

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let off = base.track_offset(bad, bad);
        assert_eq!((off.track.top, off.track.end), (0.0, 0.0));
        assert_eq!(base.track_inset(bad).track.inset, base.track.inset);
        assert_eq!(base.width(bad).width, base.width);
        assert_eq!(base.hover_width(bad).hover_width, base.hover_width);
        assert_eq!(base.min_thumb(bad).track.min_thumb, base.track.min_thumb);
        assert_eq!(base.device_pixels(2.0).device_pixels(bad).track.pixels, 0.0);
        let wk = base.webkit_parts(bad, bad, bad);
        assert_eq!(
            (wk.track.strip, wk.track.border, wk.track.edge, wk.track.inset),
            (base.track.strip, base.track.border, base.track.border, base.track.inset)
        );
        assert!(wk.width.is_finite() && wk.hover_width.is_finite());
    }
    let signed = base.track_offset(-4.0, -6.5);
    assert_eq!((signed.track.top, signed.track.end), (0.0, -6.5));
    let finite = base.track_offset(12.0, 3.5);
    assert_eq!((finite.track.top, finite.track.end), (12.0, 3.5));

    for hold_until in [f64::INFINITY, 1.0e30] {
        let mut st = BarState::Overlay { phase: Phase::HeldScrolled { hold_until }, glide: Glide::Idle };
        let fx = step(
            &mut st,
            Event::LetGo {
                pressed: false,
                revealed: false,
                area_reveals: true,
                now: 0.0,
                hold: Duration::from_millis(500),
                fade_tail: 0.2,
            },
        );
        assert!(fx.into_iter().any(|e| e == Effect::Opacity(Opacity::Pulse { hold: Duration::MAX })));
    }
    for bad_now in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut st = BarState::Overlay { phase: Phase::Held, glide: Glide::Idle };
        step(
            &mut st,
            Event::LetGo {
                pressed: false,
                revealed: false,
                area_reveals: false,
                now: bad_now,
                hold: Duration::from_secs(1),
                fade_tail: 0.5,
            },
        );
        assert_eq!(st, BarState::Overlay { phase: Phase::Pulsing { hold_until: 1.0, until: 1.5 }, glide: Glide::Idle });
        let mut fst = BarState::Overlay { phase: Phase::Hidden, glide: Glide::Idle };
        step(
            &mut fst,
            Event::Follow(Follow {
                shows: true,
                overlay: true,
                scrolled: true,
                instant: false,
                resized: false,
                lengthened: false,
                extent_changed: false,
                pressed: false,
                revealed: false,
                now: bad_now,
                hold: Duration::from_secs(1),
                fade_tail: 0.5,
            }),
        );
        assert_eq!(
            fst,
            BarState::Overlay { phase: Phase::Pulsing { hold_until: 1.0, until: 1.5 }, glide: Glide::Idle }
        );
    }
    let mut nan_st = BarState::Overlay { phase: Phase::HeldScrolled { hold_until: f64::NAN }, glide: Glide::Idle };
    let fx = step(
        &mut nan_st,
        Event::LetGo {
            pressed: false,
            revealed: false,
            area_reveals: true,
            now: 0.0,
            hold: Duration::from_secs(1),
            fade_tail: 0.2,
        },
    );
    assert_eq!(nan_st, BarState::Overlay { phase: Phase::Hidden, glide: Glide::Idle });
    assert!(fx.into_iter().any(|e| e == Effect::Opacity(Opacity::Set(0.0))));
}
