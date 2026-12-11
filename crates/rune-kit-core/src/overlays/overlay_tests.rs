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
