use rune::{Cx, Env, Runtime, col, el, text};

use super::*;
use crate::overlays::popover::fit_scroll;
use crate::{HoverCard, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no element with key {key:?}"))
}

#[test]
fn all_twelve_placements_split_to_side_and_align() {
    let cases = [
        (Placement::Top, (Side::Top, Align::Center), Vec2::new(0.5, 1.0)),
        (Placement::TopStart, (Side::Top, Align::Start), Vec2::new(0.0, 1.0)),
        (Placement::TopEnd, (Side::Top, Align::End), Vec2::new(1.0, 1.0)),
        (Placement::Bottom, (Side::Bottom, Align::Center), Vec2::new(0.5, 0.0)),
        (Placement::BottomStart, (Side::Bottom, Align::Start), Vec2::new(0.0, 0.0)),
        (Placement::BottomEnd, (Side::Bottom, Align::End), Vec2::new(1.0, 0.0)),
        (Placement::Left, (Side::Left, Align::Center), Vec2::new(1.0, 0.5)),
        (Placement::LeftStart, (Side::Left, Align::Start), Vec2::new(1.0, 0.0)),
        (Placement::LeftEnd, (Side::Left, Align::End), Vec2::new(1.0, 1.0)),
        (Placement::Right, (Side::Right, Align::Center), Vec2::new(0.0, 0.5)),
        (Placement::RightStart, (Side::Right, Align::Start), Vec2::new(0.0, 0.0)),
        (Placement::RightEnd, (Side::Right, Align::End), Vec2::new(0.0, 1.0)),
    ];
    for (placement, expected_split, expected_origin) in cases {
        let (side, align) = placement.split();
        assert_eq!((side, align), expected_split, "{placement:?}");
        assert_eq!(anchor_origin(side, align), expected_origin, "{placement:?}");
    }
}

#[test]
fn overlay_key_helpers_and_layer_order_stay_canonical() {
    assert_eq!(trigger_key("menu"), "menu-trigger");
    assert_eq!(scrim_key("menu"), "menu-scrim");
    assert_eq!(content_key("menu"), "menu-content");

    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let s = scrim(scrim_key("p"), |_: &mut ()| {});
    push_raised_anchored(&k, &mut layer, Some(s), col().key(content_key("p")), "p-trigger", Side::Bottom, Align::Start, 4.0, (None, None));
    assert_eq!(layer.len(), 2, "scrim mounts before anchored surface");

    let mut tx_layer = Vec::new();
    let s_tx = scrim_tx(scrim_key("ptx"), |_: &mut (), _: &mut Tx| {});
    push_raised_anchored(&k, &mut tx_layer, Some(s_tx), col().key(content_key("ptx")), "ptx-trigger", Side::Bottom, Align::Start, 4.0, (None, None));
    assert_eq!(tx_layer.len(), 2, "scrim_tx mounts before anchored surface");

    let mut modal_layer = Vec::new();
    let d = dismissal(scrim_key("m"), |_: &mut ()| {});
    push_anchored_modal(&k, &mut modal_layer, Some(d), col().key("m-menu"), "m-trigger", Placement::BottomStart, 6.0, false);
    assert_eq!(modal_layer.len(), 2, "modal scrim mounts before anchored modal surface");

    let mut modal_tx_layer = Vec::new();
    let d_tx = dismissal_tx(scrim_key("mtx"), |_: &mut (), _: &mut Tx| {});
    push_anchored_modal(&k, &mut modal_tx_layer, Some(d_tx), col().key("mtx-menu"), "mtx-trigger", Placement::LeftStart, 6.0, false);
    assert_eq!(modal_tx_layer.len(), 2, "modal dismissal_tx scrim mounts before anchored modal surface");
}

#[test]
fn anchor_with_spacious_placement_and_flip_neighbor_cases_unchanged() {
    struct S {
        y: f32,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let content = col().key("popup").w(120.0).h(60.0).child(text("Note"));
        let layer = vec![anchor_with(k.motion.overlay, content, "trig", Placement::BottomStart, 4.0)];
        root(
            el().w_full().h_full().child(el().key("trig").absolute(100.0, s.y).size(60.0, 20.0)),
            layer,
        )
    }

    // Room below: sits 4 pt below trigger with its authored 120 x 60 size.
    let mut rt = Runtime::new(S { y: 80.0 }, view, (500.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt);
    let trig = find(&rt, "trig").target;
    let pop = find(&rt, "popup").target;
    assert!((pop[2] - 120.0).abs() < 0.5 && (pop[3] - 60.0).abs() < 0.5, "authored size kept: {pop:?}");
    assert!((pop[0] - trig[0]).abs() < 0.5, "start aligned: {pop:?} vs {trig:?}");
    assert!((pop[1] - (trig[1] + trig[3] + 4.0)).abs() < 0.5, "below trigger: {pop:?} vs {trig:?}");

    // Near bottom with room above: flips above trigger, size still 120 x 60.
    rt.update(|s, _| s.y = 350.0);
    settle(&mut rt);
    let trig = find(&rt, "trig").target;
    let pop = find(&rt, "popup").target;
    assert!((pop[2] - 120.0).abs() < 0.5 && (pop[3] - 60.0).abs() < 0.5, "authored size kept on flip: {pop:?}");
    assert!((pop[1] + pop[3] + 4.0 - trig[1]).abs() < 0.5, "flipped above trigger: {pop:?} vs {trig:?}");
}

#[test]
fn anchor_with_clamps_overflowing_overlay_inside_small_window() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        // Direct anchor_with: tall scrollable body that fits on neither side of a centered trigger
        // in a 160 pt tall window (only ~58 pt available above or below).
        let tall = col()
            .key("tall-overlay")
            .w(140.0)
            .min_h(0.0)
            .child(fit_scroll(col().child(el().w(140.0).h(260.0))));
        layer.push(anchor_with(k.motion.overlay, tall, "trig", Placement::BottomStart, 4.0));

        // HoverCard also goes through anchor_with: a shrinking scrollable card must fit inside
        // the window instead of overflowing off-screen.
        let hc_trigger = HoverCard::new("hc")
            .trigger(el().key("hc-box").size(60.0, 20.0))
            .width(120.0)
            .placement(Placement::BottomStart)
            .open(true)
            .child(col().min_h(0.0).shrink().child(fit_scroll(col().child(el().w(112.0).h(260.0)))))
            .build(&k, &mut layer);

        root(
            el().w_full()
                .h_full()
                .child(el().key("trig").absolute(20.0, 70.0).size(60.0, 20.0))
                .child(el().absolute(180.0, 70.0).w(60.0).child(hc_trigger)),
            layer,
        )
    }

    let mut rt = Runtime::new((), view, (360.0, 160.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tall = find(&rt, "tall-overlay").target;
    assert!(
        tall[3] <= 60.0,
        "anchor_with must clamp overflowing overlay via anchored_fit to available side room (<= 60 pt), got {tall:?}"
    );
    assert!(
        tall[1] >= 7.5 && tall[1] + tall[3] <= 152.5,
        "clamped anchor_with overlay must stay inside window margins, got {tall:?}"
    );

    let hc = find(&rt, "hc-card").target;
    assert!(
        hc[3] <= 66.0,
        "HoverCard via anchor_with must clamp overflowing card inside small window, got {hc:?}"
    );
    assert!(
        hc[1] >= 7.5 && hc[1] + hc[3] <= 152.5,
        "clamped HoverCard must stay inside window margins, got {hc:?}"
    );
}

#[test]
fn popover_boundary_confines_placement_and_defaults_to_unbounded() {
    struct State {
        boundary: Option<&'static str>,
        clear_after: bool,
        split: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let make_popover = || {
            let mut pop = Popover::new("pop")
                .placement(Placement::RightStart)
                .gutter(8.0)
                .width(220.0)
                .open(true)
                .child(el().size(180.0, 40.0));
            if let Some(b) = s.boundary {
                pop = pop.boundary(b);
            }
            if s.clear_after {
                pop = pop.boundary("");
            }
            pop
        };
        let trigger = if s.split {
            make_popover().build_overlay(&k, &mut layer);
            Popover::new("pop")
                .trigger(el().size(80.0, 30.0))
                .open(true)
                .build_trigger(&k)
        } else {
            make_popover()
                .trigger(el().size(80.0, 30.0))
                .build(&k, &mut layer)
        };
        let pane = el()
            .key("pane")
            .absolute(100.0, 0.0)
            .size(400.0, 600.0)
            .child(el().absolute(300.0, 100.0).w(80.0).child(trigger));
        let drawer = el().key("drawer").absolute(500.0, 0.0).size(300.0, 600.0);
        root(el().size(800.0, 600.0).child(pane).child(drawer), layer)
    }

    // Default (unset boundary): sits right of trigger (x = 488), spilling into drawer [500, 800].
    let mut rt = Runtime::new(
        State { boundary: None, clear_after: false, split: false },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let unbounded = find(&rt, "pop-content").target;
    assert!(
        unbounded[0] >= 480.0,
        "unbounded Popover should sit right of trigger into window space, got {unbounded:?}"
    );

    // With boundary("pane"): flips left to stay within pane [108, 492] (left of trigger x = 400).
    rt.update(|s, _| s.boundary = Some("pane"));
    settle(&mut rt);
    let bounded = find(&rt, "pop-content").target;
    assert!(
        bounded[0] >= 108.0 - 0.5 && bounded[0] + bounded[2] <= 492.0 + 0.5,
        "bounded Popover must stay inside pane [108, 492], got {bounded:?}"
    );
    assert!(
        bounded[0] + bounded[2] <= 400.0,
        "bounded Popover must flip left of trigger (x = 400), got {bounded:?}"
    );

    // Split build_trigger + build_overlay applies the same boundary.
    rt.update(|s, _| s.split = true);
    settle(&mut rt);
    let bounded_split = find(&rt, "pop-content").target;
    assert_eq!(bounded_split, bounded, "split Popover::build_overlay must match Popover::build");

    // Passing an empty string clears a previously configured boundary.
    rt.update(|s, _| {
        s.split = false;
        s.clear_after = true;
    });
    settle(&mut rt);
    let cleared = find(&rt, "pop-content").target;
    assert_eq!(cleared, unbounded, "empty boundary must restore default window placement");

    // Missing boundary key falls back to full-window placement.
    rt.update(|s, _| {
        s.clear_after = false;
        s.boundary = Some("no-such-pane");
    });
    settle(&mut rt);
    let missing = find(&rt, "pop-content").target;
    assert_eq!(missing, unbounded, "missing boundary key must fall back to window placement");
}

#[test]
fn hover_card_boundary_confines_placement_and_defaults_to_unbounded() {
    struct State {
        boundary: Option<&'static str>,
        clear_after: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut card = HoverCard::new("hc")
            .trigger(el().size(80.0, 30.0))
            .placement(Placement::RightStart)
            .gutter(8.0)
            .width(220.0)
            .open(true)
            .child(el().size(180.0, 40.0));
        if let Some(b) = s.boundary {
            card = card.boundary(b);
        }
        if s.clear_after {
            card = card.boundary("");
        }
        let trigger = card.build(&k, &mut layer);
        let pane = el()
            .key("pane")
            .absolute(100.0, 0.0)
            .size(400.0, 600.0)
            .child(el().absolute(300.0, 100.0).w(80.0).child(trigger));
        let drawer = el().key("drawer").absolute(500.0, 0.0).size(300.0, 600.0);
        root(el().size(800.0, 600.0).child(pane).child(drawer), layer)
    }

    // Default (unset boundary): sits right of trigger (x = 488), spilling into drawer [500, 800].
    let mut rt = Runtime::new(
        State { boundary: None, clear_after: false },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let unbounded = find(&rt, "hc-card").target;
    assert!(
        unbounded[0] >= 480.0,
        "unbounded HoverCard should sit right of trigger into window space, got {unbounded:?}"
    );

    // With boundary("pane"): flips left to stay within pane [108, 492] (left of trigger x = 400).
    rt.update(|s, _| s.boundary = Some("pane"));
    settle(&mut rt);
    let bounded = find(&rt, "hc-card").target;
    assert!(
        bounded[0] >= 108.0 - 0.5 && bounded[0] + bounded[2] <= 492.0 + 0.5,
        "bounded HoverCard must stay inside pane [108, 492], got {bounded:?}"
    );
    assert!(
        bounded[0] + bounded[2] <= 400.0,
        "bounded HoverCard must flip left of trigger (x = 400), got {bounded:?}"
    );

    // Passing an empty string clears a previously configured boundary.
    rt.update(|s, _| s.clear_after = true);
    settle(&mut rt);
    let cleared = find(&rt, "hc-card").target;
    assert_eq!(cleared, unbounded, "empty boundary must restore default window placement");

    // Missing boundary key falls back to full-window placement.
    rt.update(|s, _| {
        s.clear_after = false;
        s.boundary = Some("no-such-pane");
    });
    settle(&mut rt);
    let missing = find(&rt, "hc-card").target;
    assert_eq!(missing, unbounded, "missing boundary key must fall back to window placement");
}
#[test]
fn tooltip_style_from_kit_follows_radius_sm_menu_metrics_and_popup_backdrop() {
    use crate::{MenuMetrics, PopupBackdrop, Radius};

    // Default neutral kit keeps 4.0 radius and exact Compact / Large / Standard fills and borders.
    for dark in [false, true] {
        let k = Kit::neutral(dark);
        let compact = TooltipStyle::from_kit(&k, TooltipAppearance::Compact);
        let large = TooltipStyle::from_kit(&k, TooltipAppearance::Large);
        let standard = TooltipStyle::from_kit(&k, TooltipAppearance::Standard);
        assert_eq!(compact.radius, 4.0);
        assert_eq!(large.radius, 4.0);
        assert_eq!(standard.radius, 4.0);
        assert_eq!(compact.fill, k.c.layer_01);
        assert_eq!(compact.border, None);
        assert_eq!(large.fill, k.c.layer_01);
        assert_eq!(large.border, None);
        assert_eq!(standard.fill, k.c.surface_float);
        assert_eq!(standard.border, Some((1.0, k.c.border_weak)));
    }

    // Square radius gives 0.0 across every appearance, and bad floats clamp >= 0.0.
    let mut sq = Kit::neutral(true);
    sq.radius = Radius::square();
    for app in [TooltipAppearance::Compact, TooltipAppearance::Large, TooltipAppearance::Standard] {
        assert_eq!(TooltipStyle::from_kit(&sq, app).radius, 0.0);
    }
    for bad in [-8.0, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut k = Kit::neutral(true);
        k.radius = Radius { xs: bad, sm: bad, md: bad, lg: bad, xl: bad };
        for app in [TooltipAppearance::Compact, TooltipAppearance::Large, TooltipAppearance::Standard] {
            let r = TooltipStyle::from_kit(&k, app).radius;
            assert_eq!(r, 0.0, "bad radius {bad} must clamp to 0.0 for {app:?}");
        }
    }

    // MenuMetrics fill and border overrides inherit cleanly on Compact, Large, and Standard.
    let custom_fill = Color::srgb(0x1f2938);
    let custom_border = Color::srgb(0x738ca6);
    let mut k_menu = Kit::neutral(true);
    k_menu.metrics.menu = Some(MenuMetrics {
        fill: Some(custom_fill),
        border_width: 1.5,
        standard_inner_border: 2.0,
        border_color: Some(custom_border),
        ..MenuMetrics::kit(&k_menu)
    });
    let c_style = TooltipStyle::from_kit(&k_menu, TooltipAppearance::Compact);
    let l_style = TooltipStyle::from_kit(&k_menu, TooltipAppearance::Large);
    let s_style = TooltipStyle::from_kit(&k_menu, TooltipAppearance::Standard);
    assert_eq!(c_style.fill, custom_fill);
    assert_eq!(c_style.border, Some((1.5, custom_border)));
    assert_eq!(l_style.fill, custom_fill);
    assert_eq!(l_style.border, Some((1.5, custom_border)));
    assert_eq!(s_style.fill, custom_fill);
    assert_eq!(s_style.border, Some((2.0, custom_border)));

    // standard_inner_border == 0.0 removes the Standard tooltip border.
    let mut k_noborder = Kit::neutral(true);
    k_noborder.metrics.menu = Some(MenuMetrics {
        standard_inner_border: 0.0,
        ..MenuMetrics::kit(&k_noborder)
    });
    assert_eq!(TooltipStyle::from_kit(&k_noborder, TooltipAppearance::Standard).border, None);

    // PopupBackdrop frosted alpha and explicit tint flow into TooltipStyle::from_kit fill.
    let mut k_frosted = Kit::neutral(true);
    k_frosted.metrics.popup_backdrop = Some(PopupBackdrop::frosted(20.0, 0.75));
    let expected_compact = k_frosted.alpha(k_frosted.c.layer_01, k_frosted.c.layer_01.a * 0.75);
    let expected_std = k_frosted.alpha(k_frosted.c.surface_float, k_frosted.c.surface_float.a * 0.75);
    assert_eq!(TooltipStyle::from_kit(&k_frosted, TooltipAppearance::Compact).fill, expected_compact);
    assert_eq!(TooltipStyle::from_kit(&k_frosted, TooltipAppearance::Standard).fill, expected_std);

    let tint = Color::srgb(0x1a334c).alpha(0.85);
    let mut k_tinted = Kit::neutral(true);
    k_tinted.metrics.popup_backdrop = Some(PopupBackdrop::tinted(16.0, tint));
    assert_eq!(TooltipStyle::from_kit(&k_tinted, TooltipAppearance::Compact).fill, tint);
    assert_eq!(TooltipStyle::from_kit(&k_tinted, TooltipAppearance::Standard).fill, tint);
}

#[test]
fn tooltip_closed_overlay_pushes_zero_elements() {
    let k = Kit::neutral(true);
    let style = TooltipStyle::neutral(true);
    let mut layer = Vec::new();
    Tooltip::new("closed-kit")
        .anchor_key("target")
        .label("Hidden")
        .open(false)
        .build_overlay(&k, &mut layer);
    Tooltip::new("closed-style")
        .anchor_rect([10.0, 10.0, 40.0, 20.0])
        .label("Hidden")
        .open(false)
        .render_overlay(&style, &mut layer);
    assert!(layer.is_empty(), "closed build_overlay / render_overlay must push 0 elements");
}

#[test]
fn tooltip_anchor_key_anchor_rect_gutter_and_overlay_builders() {
    #[derive(Clone, Copy)]
    enum Mode {
        Key { gutter: f32 },
        Rect,
        KeyThenRect,
        RectThenKey,
    }
    struct State {
        mode: Mode,
        use_render_overlay: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let style = TooltipStyle::from_kit(&k, TooltipAppearance::Compact);
        let mut layer = Vec::new();
        let mut tip = Tooltip::new("tip")
            .label("Save")
            .placement(Placement::BottomStart)
            .open(true);
        tip = match s.mode {
            Mode::Key { gutter } => tip.anchor_key("ext-anchor").gutter(gutter),
            Mode::Rect => tip.anchor_rect([120.0, 220.0, 20.0, 20.0]),
            Mode::KeyThenRect => tip.anchor_key("ext-anchor").anchor_rect([120.0, 220.0, 20.0, 20.0]),
            Mode::RectThenKey => tip.anchor_rect([120.0, 220.0, 20.0, 20.0]).anchor_key("ext-anchor"),
        };
        if s.use_render_overlay {
            tip.render_overlay(&style, &mut layer);
        } else {
            tip.build_overlay(&k, &mut layer);
        }
        root(
            el().size(400.0, 260.0)
                .child(el().key("ext-anchor").absolute(40.0, 50.0).size(60.0, 20.0)),
            layer,
        )
    }

    // Default gutter 4.0 below ext-anchor (y = 50 + 20 + 4 = 74).
    let mut rt = Runtime::new(
        State { mode: Mode::Key { gutter: 4.0 }, use_render_overlay: false },
        view,
        (400.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(
        !rt.elements().iter().any(|e| e.key.as_deref() == Some("tip-trigger")),
        "build_overlay must not mount a trigger wrapper"
    );
    let t4 = find(&rt, "tip-tooltip").target;
    assert!((t4[0] - 40.0).abs() < 0.5 && (t4[1] - 74.0).abs() < 0.5, "4 pt gutter: {t4:?}");

    // Custom gutter 14.0 shifts tooltip 10 pt further down (y = 84).
    rt.update(|s, _| s.mode = Mode::Key { gutter: 14.0 });
    settle(&mut rt);
    let t14 = find(&rt, "tip-tooltip").target;
    assert!((t14[1] - 84.0).abs() < 0.5, "14 pt gutter: {t14:?}");

    // anchor_rect near bottom edge (y = 220 + 20 + 4 = 244, window height 260 with 8 pt margin -> flips above).
    rt.update(|s, _| {
        s.mode = Mode::Rect;
        s.use_render_overlay = true;
    });
    settle(&mut rt);
    let trect = find(&rt, "tip-tooltip").target;
    assert!((trect[0] - 120.0).abs() < 0.5, "rect x aligned: {trect:?}");
    assert!(trect[1] + trect[3] + 4.0 <= 220.5, "rect flipped above anchor: {trect:?}");

    // Last anchor setter wins: anchor_key then anchor_rect uses rect; anchor_rect then anchor_key uses key.
    rt.update(|s, _| s.mode = Mode::KeyThenRect);
    settle(&mut rt);
    assert_eq!(find(&rt, "tip-tooltip").target, trect);

    rt.update(|s, _| s.mode = Mode::RectThenKey);
    settle(&mut rt);
    assert_eq!(find(&rt, "tip-tooltip").target, t4);
}

#[test]
fn tooltip_boundary_confines_placement_and_empty_restores_window() {
    struct State {
        boundary: Option<&'static str>,
        clear_after: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut tip = Tooltip::new("btip")
            .anchor_key("pane-anchor")
            .placement(Placement::RightStart)
            .gutter(8.0)
            .label("Long tooltip label for boundary flip")
            .open(true);
        if let Some(b) = s.boundary {
            tip = tip.boundary(b);
        }
        if s.clear_after {
            tip = tip.boundary("");
        }
        tip.build_overlay(&k, &mut layer);
        let pane = el()
            .key("pane")
            .absolute(100.0, 0.0)
            .size(360.0, 400.0)
            .child(el().key("pane-anchor").absolute(300.0, 100.0).size(40.0, 24.0));
        root(el().size(800.0, 400.0).child(pane), layer)
    }

    let mut rt = Runtime::new(
        State { boundary: None, clear_after: false },
        view,
        (800.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let unbounded = find(&rt, "btip-tooltip").target;
    assert!(unbounded[0] >= 440.0, "unbounded tooltip sits right of anchor: {unbounded:?}");

    // With boundary("pane"), tooltip flips left to stay inside pane [108, 452].
    rt.update(|s, _| s.boundary = Some("pane"));
    settle(&mut rt);
    let bounded = find(&rt, "btip-tooltip").target;
    assert!(
        bounded[0] >= 108.0 - 0.5 && bounded[0] + bounded[2] <= 400.0,
        "bounded tooltip must flip left inside pane: {bounded:?}"
    );

    // Passing empty boundary("") restores full-window placement.
    rt.update(|s, _| s.clear_after = true);
    settle(&mut rt);
    assert_eq!(find(&rt, "btip-tooltip").target, unbounded);
}

#[test]
fn tooltip_on_escape_dismisses_without_moving_keyboard_focus() {
    use rune::{Key, KeyEvent, Mods};
    use crate::Button;

    struct State {
        open: bool,
        escapes: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Tooltip::new("save-tip")
            .trigger(Button::new("Save").build(&k).key("save-btn"))
            .label("Saves changes")
            .open(s.open)
            .on_escape(|s: &mut State, _| {
                s.escapes += 1;
                s.open = false;
            })
            .build(&k, &mut layer);
        root(col().size(320.0, 200.0).padding(24.0).child(trigger), layer)
    }

    let mut rt = Runtime::new(State { open: true, escapes: 0 }, view, (320.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("save-btn", true));
    settle(&mut rt);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("save-tip-tooltip")));

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.escapes, 1);
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("save-tip-tooltip")));
    let focused = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    assert_eq!(focused.as_deref(), Some("save-btn"), "Escape must dismiss tooltip without moving focus");
}
