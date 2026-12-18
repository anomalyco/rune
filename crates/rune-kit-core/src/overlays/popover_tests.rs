use rune::{Cx, Env, Runtime, col, el, text};

use super::*;

const WIN: (f32, f32) = (400.0, 300.0);

#[test]
fn flips_above_near_the_bottom_edge() {
    let r = anchor_rect([20.0, 250.0, 60.0, 270.0], (100.0, 80.0), Placement::BottomStart, 4.0, WIN);
    assert_eq!(r, [20.0, 166.0, 120.0, 246.0]);
    let roomy = anchor_rect([20.0, 20.0, 60.0, 40.0], (100.0, 80.0), Placement::BottomStart, 4.0, WIN);
    assert_eq!(roomy, [20.0, 44.0, 120.0, 124.0]);
}

#[test]
fn flips_left_near_the_right_edge() {
    let r = anchor_rect([340.0, 100.0, 380.0, 120.0], (100.0, 80.0), Placement::Right, 4.0, WIN);
    assert_eq!(r[0], 236.0);
    assert_eq!(r[2], 336.0);
}

#[test]
fn left_start_left_end_and_right_end_align_and_flip() {
    let trigger = [180.0, 120.0, 220.0, 150.0];
    assert_eq!(anchor_rect(trigger, (80.0, 50.0), Placement::LeftStart, 4.0, WIN), [96.0, 120.0, 176.0, 170.0]);
    assert_eq!(anchor_rect(trigger, (80.0, 50.0), Placement::LeftEnd, 4.0, WIN), [96.0, 100.0, 176.0, 150.0]);
    assert_eq!(anchor_rect(trigger, (80.0, 50.0), Placement::RightEnd, 4.0, WIN), [224.0, 100.0, 304.0, 150.0]);

    // Near the left edge, LeftStart flips right while keeping top alignment.
    let flipped = anchor_rect([20.0, 120.0, 60.0, 150.0], (80.0, 50.0), Placement::LeftStart, 4.0, WIN);
    assert_eq!(flipped, [64.0, 120.0, 144.0, 170.0]);

    // Near the top edge, RightEnd flips vertical alignment to Start so it stays inside the window.
    let flipped_y = anchor_rect([40.0, 12.0, 80.0, 32.0], (80.0, 50.0), Placement::RightEnd, 4.0, WIN);
    assert_eq!(flipped_y, [84.0, 12.0, 164.0, 62.0]);
}

#[test]
fn clamps_inside_the_window() {
    // End-aligned under a trigger at the left edge would hang off the left; it flips to start.
    let r = anchor_rect([10.0, 20.0, 30.0, 40.0], (100.0, 40.0), Placement::BottomEnd, 4.0, WIN);
    assert_eq!(r[0], 10.0);
    // Centred over a trigger at the right edge shifts back to 8 points inside.
    let r = anchor_rect([380.0, 100.0, 398.0, 120.0], (100.0, 40.0), Placement::Bottom, 4.0, WIN);
    assert_eq!(r[2], 392.0);
}

#[test]
fn anchored_mounts_beside_its_trigger() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let surface = raised(&k, col().w(120.0).h(60.0).child(text("Menu")), k.radius.md);
        let layer = vec![anchored(&k, surface, "t", Placement::BottomStart, 4.0)];
        crate::root(col().padding(40.0).child(el().key("t").w(50.0).h(20.0)), layer)
    }
    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..30 {
        rt.frame(1.0);
    }
    let trigger = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t")).unwrap().target;
    let word = rt.elements().into_iter().find(|e| e.text.as_deref() == Some("Menu")).unwrap().target;
    assert!((word[0] - trigger[0]).abs() < 8.0, "{word:?} under {trigger:?}");
    assert!(word[1] >= trigger[1] + trigger[3] + 4.0, "{word:?} below {trigger:?}");
}

#[test]
fn long_title_keeps_close_button_inside_surface() {
    const LONG_TITLE: &str = r#"#2 response body · "slideshow": { "author": "Yours Truly", "date": "date of publication", "title": "Sample Slide Show" }"#;
    fn view(title: &&'static str, _: &mut Cx<&'static str>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = crate::Popover::new("details")
            .trigger(el().key("t").w(50.0).h(20.0))
            .title(*title)
            .child(text("Body"))
            .open(true)
            .build(&k, &mut layer);
        crate::root(col().padding(40.0).child(trigger), layer)
    }

    let mut rt = Runtime::new(LONG_TITLE, view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..30 {
        rt.frame(1.0);
    }
    let els = rt.elements();
    let content = els.iter().find(|e| e.key.as_deref() == Some("details-content")).unwrap();
    let title = els.iter().find(|e| e.key.as_deref() == Some("title")).unwrap();
    let close = els.iter().find(|e| e.key.as_deref() == Some("close")).unwrap();
    assert!((content.target[2] - 320.0).abs() < 0.5, "long title fills up to max_w 320, got {}", content.target[2]);
    assert!(
        close.target[0] >= content.target[0] && close.target[0] + close.target[2] <= content.target[0] + content.target[2] + 0.5,
        "close {:?} outside surface {:?}",
        close.target,
        content.target,
    );
    assert!(
        title.target[2] > 0.0 && title.target[0] + title.target[2] <= close.target[0] + 0.5,
        "title {:?} overlaps close {:?}",
        title.target,
        close.target,
    );
    assert_eq!(content.label.as_deref(), Some(LONG_TITLE), "surface keeps full accessible title");

    // A short title still keeps the popover at min_w(200.0) with close at the right edge.
    let mut short = Runtime::new("Share", view, (600.0, 400.0), Env::new(true, 1.0));
    short.frame(0.0);
    for _ in 0..30 {
        short.frame(1.0);
    }
    let els = short.elements();
    let content = els.iter().find(|e| e.key.as_deref() == Some("details-content")).unwrap();
    let close = els.iter().find(|e| e.key.as_deref() == Some("close")).unwrap();
    assert!((content.target[2] - 200.0).abs() < 0.5, "short title stays at min_w 200, got {}", content.target[2]);
    assert!(
        (close.target[0] + close.target[2] - (content.target[0] + content.target[2] - 12.0)).abs() < 0.5,
        "close {:?} sits 12 pt from right edge of {:?}",
        close.target,
        content.target,
    );
}

#[test]
fn long_description_wraps_inside_surface() {
    const SHORT: &str = "Short note.";
    const MEDIUM: &str = "Anyone with the link can view this page.";
    const LONG: &str = "Anyone with the link can view this workspace, comment on open threads, and inspect every shared revision.";

    struct Case {
        desc: &'static str,
        width: Option<f32>,
    }

    fn view(case: &Case, _: &mut Cx<Case>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut pop = crate::Popover::new("details")
            .trigger(el().key("t").w(50.0).h(20.0))
            .title("Share")
            .description(case.desc)
            .child(text("Body"))
            .open(true);
        if let Some(w) = case.width {
            pop = pop.width(w);
        }
        let trigger = pop.build(&k, &mut layer);
        crate::root(col().padding(40.0).child(trigger), layer)
    }

    let run = |desc: &'static str, width: Option<f32>| {
        let mut rt = Runtime::new(Case { desc, width }, view, (600.0, 400.0), Env::new(true, 1.0));
        rt.frame(0.0);
        for _ in 0..30 {
            rt.frame(1.0);
        }
        let els = rt.elements();
        let content = els.iter().find(|e| e.key.as_deref() == Some("details-content")).unwrap().target;
        let desc_el = els.iter().find(|e| e.text.as_deref() == Some(desc)).unwrap().target;
        let body = els.iter().find(|e| e.key.as_deref() == Some("body")).unwrap().target;
        (content, desc_el, body)
    };

    let (short_content, short_desc, _) = run(SHORT, None);
    assert!((short_content[2] - 200.0).abs() < 0.5, "short description stays at min_w 200, got {}", short_content[2]);
    assert!(short_desc[3] > 0.0, "short description has height: {short_desc:?}");

    let (med_content, med_desc, _) = run(MEDIUM, None);
    assert!(
        med_content[2] > 200.0 && med_content[2] <= 320.0 + 0.5,
        "medium description expands popover between 200 and 320, got {}",
        med_content[2],
    );
    assert!(
        (med_desc[3] - short_desc[3]).abs() < 0.5,
        "medium description stays one line when it fits inside max_w 320: {med_desc:?} vs {short_desc:?}",
    );

    let (long_content, long_desc, long_body) = run(LONG, None);
    assert!((long_content[2] - 320.0).abs() < 0.5, "long description fills up to max_w 320, got {}", long_content[2]);
    assert!(
        long_desc[0] >= long_content[0] + 12.0 - 0.5
            && long_desc[0] + long_desc[2] <= long_content[0] + long_content[2] - 12.0 + 0.5,
        "description {long_desc:?} overflows surface {long_content:?}",
    );
    assert!(
        long_desc[3] >= short_desc[3] * 2.0 - 0.5,
        "long description wraps onto multiple lines: {long_desc:?} vs one line {short_desc:?}",
    );
    assert!(
        long_body[1] >= long_desc[1] + long_desc[3] - 0.5,
        "body {long_body:?} overlaps wrapped description {long_desc:?}",
    );
    assert!(
        long_body[1] + long_body[3] <= long_content[1] + long_content[3] + 0.5,
        "surface {long_content:?} grows to hold wrapped description and body {long_body:?}",
    );

    for width in [160.0, 400.0] {
        let (sized_content, sized_desc, sized_body) = run(LONG, Some(width));
        assert!((sized_content[2] - width).abs() < 0.5, "explicit width {width}, got {}", sized_content[2]);
        assert!(
            sized_desc[0] >= sized_content[0] + 12.0 - 0.5
                && sized_desc[0] + sized_desc[2] <= sized_content[0] + sized_content[2] - 12.0 + 0.5,
            "description {sized_desc:?} overflows {width}-pt surface {sized_content:?}",
        );
        assert!(
            sized_desc[3] >= short_desc[3] * 2.0 - 0.5,
            "long description wraps inside {width}-pt surface: {sized_desc:?}",
        );
        assert!(
            sized_body[1] >= sized_desc[1] + sized_desc[3] - 0.5,
            "body {sized_body:?} overlaps wrapped description {sized_desc:?} at width {width}",
        );
    }
}

fn settle_rt<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_target<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .target
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

#[test]
fn anchor_rect_matches_floating_placement_and_rune_across_all_placements() {
    const ALL: [Placement; 12] = [
        Placement::Top,
        Placement::TopStart,
        Placement::TopEnd,
        Placement::Bottom,
        Placement::BottomStart,
        Placement::BottomEnd,
        Placement::Left,
        Placement::LeftStart,
        Placement::LeftEnd,
        Placement::Right,
        Placement::RightStart,
        Placement::RightEnd,
    ];
    let triggers = [
        [170.0, 130.0, 230.0, 160.0],
        [10.0, 12.0, 50.0, 32.0],
        [345.0, 12.0, 392.0, 32.0],
        [10.0, 255.0, 50.0, 280.0],
        [345.0, 255.0, 392.0, 280.0],
    ];
    for placement in ALL {
        let (side, align) = placement.split();
        for trigger in triggers {
            for gap in [0.0, 4.0, 10.0] {
                let via_popover = anchor_rect(trigger, (100.0, 60.0), placement, gap, WIN);
                let via_floating = FloatingPlacement::new(placement).gap(gap).compute(trigger, (100.0, 60.0), WIN);
                let via_rune = rune::anchor_rect(trigger, (100.0, 60.0), side, align, gap, WIN);
                assert_eq!(via_popover, via_floating.rect, "{placement:?} {trigger:?} gap={gap}");
                assert_eq!(via_popover, via_rune, "{placement:?} {trigger:?} gap={gap}");
            }
        }
    }
}

#[test]
fn styled_popover_matches_headless_placement_flip_and_clamp() {
    use crate::headless::Popover as HeadlessPopover;

    struct S {
        x: f32,
        y: f32,
        placement: Placement,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let styled = crate::Popover::new("styled")
            .trigger(el().key("st").size(60.0, 24.0))
            .placement(s.placement)
            .gutter(6.0)
            .width(120.0)
            .padding(0.0)
            .child(el().w(120.0).h(60.0))
            .open(true)
            .build(&k, &mut layer);
        let headless = HeadlessPopover::new("headless")
            .trigger(el().key("ht").size(60.0, 24.0))
            .floating(FloatingPlacement::new(s.placement).gap(6.0))
            .modal(false)
            .content(col().w(120.0).border(1.0, Color::TRANSPARENT).child(el().w(120.0).h(60.0)))
            .open(true)
            .build(&mut layer);
        crate::root(
            el().w_full()
                .h_full()
                .child(el().absolute(s.x, s.y).child(styled))
                .child(el().absolute(s.x, s.y).child(headless)),
            layer,
        )
    }

    let cases = [
        (140.0, 60.0, Placement::BottomStart),
        (140.0, 260.0, Placement::BottomStart),
        (10.0, 60.0, Placement::BottomEnd),
        (330.0, 120.0, Placement::RightStart),
        (12.0, 120.0, Placement::LeftStart),
    ];
    let mut rt = Runtime::new(
        S { x: 140.0, y: 60.0, placement: Placement::BottomStart },
        view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    for (x, y, placement) in cases {
        rt.update(|s, _| {
            s.x = x;
            s.y = y;
            s.placement = placement;
        });
        settle_rt(&mut rt);
        let st = find_target(&rt, "styled-trigger");
        let sc = find_target(&rt, "styled-content");
        let hc = find_target(&rt, "headless-content");
        let expected = FloatingPlacement::new(placement)
            .gap(6.0)
            .compute([st[0], st[1], st[0] + st[2], st[1] + st[3]], (sc[2], sc[3]), (400.0, 320.0))
            .rect;
        assert!(
            (sc[0] - hc[0]).abs() < 0.5 && (sc[1] - hc[1]).abs() < 0.5,
            "{placement:?} at ({x},{y}): styled {sc:?} vs headless {hc:?}",
        );
        assert!(
            (sc[0] - expected[0]).abs() < 0.5 && (sc[1] - expected[1]).abs() < 0.5,
            "{placement:?} at ({x},{y}): styled {sc:?} vs FloatingPlacement {expected:?}",
        );
    }
}

#[test]
fn styled_popover_delegates_dismiss_trigger_a11y_and_focus_return() {
    use rune::{Key, KeyEvent, Mods};

    struct S {
        open: bool,
        escape: bool,
        closes: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.popover_escape = s.escape;
        let mut layer = Vec::new();
        let trigger = crate::Button::new("Open")
            .on_press(|s: &mut S| s.open = true)
            .build(&k)
            .key("opener");
        let pop = crate::Popover::new("pop")
            .trigger(trigger)
            .title("Details")
            .child(crate::Button::new("Inner").build(&k).key("inner"))
            .open(s.open)
            .on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            })
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full().padding(24.0).child(pop), layer)
    }

    let mut rt = Runtime::new(
        S { open: false, escape: false, closes: 0 },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    settle_rt(&mut rt);

    // Closed: collapsed state with hasPopup="dialog" and no dangling controls reference.
    let closed_tree = rt.accessibility_json();
    let opener = find_a11y(&closed_tree, "opener").unwrap();
    assert!(has_state(opener, "collapsed"));
    assert_eq!(opener["hasPopup"], "dialog");
    assert!(opener["controls"].is_null());
    assert!(find_a11y(&closed_tree, "pop-content").is_none());

    // Open with default popover_escape = false: non-modal dialog, Escape ignored, outside press closes.
    rt.update(|s, _| s.open = true);
    settle_rt(&mut rt);
    let open_tree = rt.accessibility_json();
    let opener = find_a11y(&open_tree, "opener").unwrap();
    assert!(has_state(opener, "expanded"));
    assert_eq!(opener["hasPopup"], "dialog");
    assert_eq!(opener["controls"], rune::rune_json::json!(["pop-content"]));
    let panel = find_a11y(&open_tree, "pop-content").unwrap();
    assert_eq!(panel["role"], "dialog");
    assert_eq!(panel["name"], "Details");
    assert!(!has_state(panel, "modal"));

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.open && rt.state.closes == 0, "default popover_escape = false ignores Escape");

    rt.pointer_down(360.0, 260.0);
    rt.pointer_up(360.0, 260.0);
    settle_rt(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 1, "outside primary press dismisses popover");

    // Open with popover_escape = true: Escape dismisses and returns focus from inside to trigger.
    rt.update(|s, _| {
        s.escape = true;
        s.open = true;
    });
    settle_rt(&mut rt);
    rt.update(|_, tx| tx.focus("inner", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner"));

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle_rt(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 2, "Escape dismisses when popover_escape = true");
    assert_eq!(focused_key(&rt).as_deref(), Some("opener"), "focus returns to trigger on close");

    // Outside secondary press also dismisses through Dismiss's scrim.
    rt.update(|s, _| s.open = true);
    settle_rt(&mut rt);
    rt.secondary_down(360.0, 260.0);
    rt.secondary_up(360.0, 260.0);
    settle_rt(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 3, "outside secondary press dismisses popover");
}

#[test]
fn headless_popover_controls_toggle_and_dismiss_outside_only_and_wheel() {
    use crate::headless::{Dismiss, Popover as HeadlessPopover};
    use rune::{Key, KeyEvent, Mods, Tx};

    struct S {
        open: bool,
        with_controls: bool,
        outside_only: bool,
        closes: usize,
        bg_wheels: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut layer = Vec::new();
        let bg = el()
            .key("bg")
            .absolute(0.0, 0.0)
            .size(400.0, 300.0)
            .on_wheel(|s: &mut S, _, _| {
                s.bg_wheels += 1;
                true
            });
        let trigger = el().key("trig").size(60.0, 24.0).role("button").label("Open").focusable(true);
        let dismiss = if s.outside_only {
            Dismiss::outside_only_tx("h-scrim", |s: &mut S, tx: &mut Tx| {
                s.open = false;
                s.closes += 1;
                tx.focus("after", true);
            })
        } else {
            Dismiss::non_modal("h-scrim", |s: &mut S| {
                s.open = false;
                s.closes += 1;
            })
            .modal_wheel_outside(true)
        };
        let mut pop = HeadlessPopover::new("h")
            .trigger(trigger)
            .content(col().size(100.0, 50.0).child(text("Panel")))
            .label("Headless panel")
            .open(s.open)
            .modal(false)
            .dismiss(dismiss);
        if !s.with_controls {
            pop = pop.has_popup(None).controls(false);
        }
        let anchor = pop.build(&mut layer);
        let after = el().key("after").size(40.0, 20.0).role("button").label("After").focusable(true);
        crate::root(
            el().w_full()
                .h_full()
                .child(bg)
                .child(col().padding(20.0).gap(8.0).child(anchor).child(after)),
            layer,
        )
    }

    let mut rt = Runtime::new(
        S { open: true, with_controls: true, outside_only: true, closes: 0, bg_wheels: 0 },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    settle_rt(&mut rt);

    // Default headless Popover sets hasPopup="dialog" and controls=["h-content"].
    let tree = rt.accessibility_json();
    let trig = find_a11y(&tree, "trig").unwrap();
    assert_eq!(trig["hasPopup"], "dialog");
    assert_eq!(trig["controls"], rune::rune_json::json!(["h-content"]));

    // Dismiss::outside_only_tx ignores Escape and forwards Tx on outside press.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.open && rt.state.closes == 0);
    rt.pointer_down(360.0, 260.0);
    rt.pointer_up(360.0, 260.0);
    settle_rt(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // Opting out omits hasPopup and controls while keeping expanded; non-modal Dismiss preserves
    // its own modal_wheel_outside(true) and forwards outside wheel beneath.
    rt.update(|s, _| {
        s.with_controls = false;
        s.outside_only = false;
        s.open = true;
    });
    settle_rt(&mut rt);
    let tree = rt.accessibility_json();
    let trig = find_a11y(&tree, "trig").unwrap();
    assert!(has_state(trig, "expanded"));
    assert!(trig["hasPopup"].is_null());
    assert!(trig["controls"].is_null());

    rt.wheel(360.0, 260.0, -60.0);
    settle_rt(&mut rt);
    assert!(!rt.state.open && rt.state.closes == 2);
    assert_eq!(rt.state.bg_wheels, 1);
}

#[test]
fn non_modal_popover_inside_modal_dialog_dismisses_before_dialog_in_both_mount_orders() {
    use rune::{Key, KeyEvent, Mods};

    struct S {
        shared_layer: bool,
        dialog_open: bool,
        popover_open: bool,
        click_outside_dialog: bool,
        popover_escape: bool,
        dialog_closes: usize,
        popover_closes: usize,
        popover_btn_clicks: usize,
        dialog_btn_clicks: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.popover_escape = s.popover_escape;
        let mut layer = Vec::new();
        let mut pop_layer = Vec::new();
        let pop_target = if s.shared_layer { &mut layer } else { &mut pop_layer };

        let trigger = crate::Button::new("Pick")
            .on_press(|s: &mut S| s.popover_open = !s.popover_open)
            .build(&k)
            .key("pop-opener");
        let pop = crate::Popover::new("pop")
            .trigger(trigger)
            .title("Options")
            .width(180.0)
            .placement(Placement::BottomStart)
            .open(s.popover_open)
            .on_close(|s: &mut S| {
                s.popover_open = false;
                s.popover_closes += 1;
            })
            .child(
                col()
                    .gap(8.0)
                    .child(el().key("pop-plain").size(140.0, 24.0).child(text("Static info")))
                    .child(
                        crate::Button::new("Apply")
                            .on_press(|s: &mut S| s.popover_btn_clicks += 1)
                            .build(&k)
                            .key("pop-apply"),
                    ),
            )
            .build(&k, pop_target);

        let dlg_btn = crate::Button::new("Other")
            .on_press(|s: &mut S| s.dialog_btn_clicks += 1)
            .build(&k)
            .key("dlg-other");

        crate::Dialog::new("dlg", "Settings")
            .open(s.dialog_open)
            .width(420.0)
            .height(300.0)
            .click_outside(s.click_outside_dialog)
            .on_close(|s: &mut S| {
                s.dialog_open = false;
                s.dialog_closes += 1;
            })
            .child(
                col()
                    .w_full()
                    .h_full()
                    .padding(16.0)
                    .gap(16.0)
                    .child(pop)
                    .child(el().key("dlg-spacer").w_full().h(120.0))
                    .child(dlg_btn),
            )
            .build(&k, &mut layer);

        if !s.shared_layer {
            layer.extend(pop_layer);
        }
        crate::root(col().w_full().h_full().key("page"), layer)
    }

    let click = |rt: &mut Runtime<S>, x: f32, y: f32| {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle_rt(rt);
    };
    let right_click = |rt: &mut Runtime<S>, x: f32, y: f32| {
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        settle_rt(rt);
    };
    let center = |r: [f32; 4]| (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);

    for shared_layer in [false, true] {
        let mut rt = Runtime::new(
            S {
                shared_layer,
                dialog_open: true,
                popover_open: true,
                click_outside_dialog: true,
                popover_escape: true,
                dialog_closes: 0,
                popover_closes: 0,
                popover_btn_clicks: 0,
                dialog_btn_clicks: 0,
            },
            view,
            (800.0, 600.0),
            Env::new(true, 2.0),
        );
        settle_rt(&mut rt);

        // Backdrop scrim always spans the full window in points at HiDPI scale.
        let scrim_rect = find_target(&rt, "pop-scrim");
        assert_eq!(scrim_rect, [0.0, 0.0, 800.0, 600.0], "shared={shared_layer}");

        // 1. Clicking interactive button inside Popover keeps both open and fires the button.
        let (ax, ay) = center(find_target(&rt, "pop-apply"));
        click(&mut rt, ax, ay);
        assert!(rt.state.popover_open && rt.state.dialog_open, "shared={shared_layer}: button click keeps both open");
        assert_eq!(rt.state.popover_btn_clicks, 1, "shared={shared_layer}");

        // 2. Clicking plain static text/padding inside Popover keeps both open.
        let (px, py) = center(find_target(&rt, "pop-plain"));
        click(&mut rt, px, py);
        assert!(rt.state.popover_open && rt.state.dialog_open, "shared={shared_layer}: plain popover press keeps both open");
        right_click(&mut rt, px, py);
        assert!(rt.state.popover_open && rt.state.dialog_open, "shared={shared_layer}: plain popover secondary press keeps both open");

        // 3. Clicking inside Dialog outside Popover closes Popover only (without activating dialog button).
        let (ox, oy) = center(find_target(&rt, "dlg-other"));
        click(&mut rt, ox, oy);
        assert!(!rt.state.popover_open, "shared={shared_layer}: click inside dialog closes popover");
        assert!(rt.state.dialog_open && rt.state.dialog_closes == 0, "shared={shared_layer}: dialog stays open");
        assert_eq!(rt.state.popover_closes, 1, "shared={shared_layer}");
        assert_eq!(rt.state.dialog_btn_clicks, 0, "shared={shared_layer}: scrim swallows dismiss click");

        // Now that Popover is closed, clicking inside Dialog activates the dialog button normally.
        click(&mut rt, ox, oy);
        assert_eq!(rt.state.dialog_btn_clicks, 1, "shared={shared_layer}");
        assert!(rt.state.dialog_open, "shared={shared_layer}");

        // 4. Secondary press inside Dialog outside Popover closes Popover only.
        rt.update(|s, _| s.popover_open = true);
        settle_rt(&mut rt);
        right_click(&mut rt, ox, oy);
        assert!(!rt.state.popover_open && rt.state.dialog_open, "shared={shared_layer}: secondary click inside dialog closes popover only");
        assert_eq!(rt.state.popover_closes, 2, "shared={shared_layer}");

        // 5. Clicking outside BOTH closes Popover first without closing Dialog; second click closes Dialog.
        rt.update(|s, _| s.popover_open = true);
        settle_rt(&mut rt);
        click(&mut rt, 12.0, 12.0);
        assert!(!rt.state.popover_open, "shared={shared_layer}: first outside click closes popover");
        assert!(rt.state.dialog_open && rt.state.dialog_closes == 0, "shared={shared_layer}: first outside click keeps dialog open");
        assert_eq!(rt.state.popover_closes, 3, "shared={shared_layer}");

        click(&mut rt, 12.0, 12.0);
        assert!(!rt.state.dialog_open && rt.state.dialog_closes == 1, "shared={shared_layer}: second outside click closes dialog");
        assert_eq!(rt.state.popover_closes, 3, "shared={shared_layer}");

        // 6. Secondary press outside BOTH closes Popover first; second closes Dialog.
        rt.update(|s, _| {
            s.dialog_open = true;
            s.popover_open = true;
        });
        settle_rt(&mut rt);
        right_click(&mut rt, 12.0, 12.0);
        assert!(!rt.state.popover_open && rt.state.dialog_open, "shared={shared_layer}: first outside secondary press closes popover only");
        right_click(&mut rt, 12.0, 12.0);
        assert!(!rt.state.dialog_open && rt.state.dialog_closes == 2, "shared={shared_layer}: second outside secondary press closes dialog");

        // 7. Normal Dialog outside press with Popover closed still closes Dialog on the first click.
        rt.update(|s, _| {
            s.dialog_open = true;
            s.popover_open = false;
        });
        settle_rt(&mut rt);
        click(&mut rt, 12.0, 12.0);
        assert!(!rt.state.dialog_open && rt.state.dialog_closes == 3, "shared={shared_layer}: dialog closes directly when popover closed");

        // 8. Escape order: with popover_escape = true, first Escape closes Popover and returns focus
        //    to its trigger inside Dialog; second Escape closes Dialog.
        rt.update(|s, _| {
            s.dialog_open = true;
            s.popover_open = true;
            s.popover_escape = true;
        });
        settle_rt(&mut rt);
        rt.update(|_, tx| tx.focus("pop-apply", true));
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("pop-apply"), "shared={shared_layer}");

        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        settle_rt(&mut rt);
        assert!(!rt.state.popover_open && rt.state.dialog_open, "shared={shared_layer}: first Escape closes popover only");
        assert_eq!(focused_key(&rt).as_deref(), Some("pop-opener"), "shared={shared_layer}: focus returns to trigger");

        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        settle_rt(&mut rt);
        assert!(!rt.state.dialog_open && rt.state.dialog_closes == 4, "shared={shared_layer}: second Escape closes dialog");

        // 9. With popover_escape = false (kit default), Escape skips popover and closes Dialog.
        rt.update(|s, _| {
            s.dialog_open = true;
            s.popover_open = true;
            s.popover_escape = false;
        });
        settle_rt(&mut rt);
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        settle_rt(&mut rt);
        assert!(!rt.state.dialog_open && rt.state.dialog_closes == 5, "shared={shared_layer}: popover_escape=false preserves Escape to dialog");

        // 10. Modal Dialog with click_outside(false): outside click closes Popover, second leaves Dialog open.
        rt.update(|s, _| {
            s.dialog_open = true;
            s.popover_open = true;
            s.click_outside_dialog = false;
        });
        settle_rt(&mut rt);
        click(&mut rt, 12.0, 12.0);
        assert!(!rt.state.popover_open && rt.state.dialog_open, "shared={shared_layer}: outside click closes popover on click_outside(false) dialog");
        click(&mut rt, 12.0, 12.0);
        assert!(rt.state.dialog_open && rt.state.dialog_closes == 5, "shared={shared_layer}: click_outside(false) dialog stays open");
    }
}

#[test]
fn nested_popovers_inside_modal_dialog_and_background_popover_isolation() {
    struct S {
        shared_layer: bool,
        bg_pop_open: bool,
        dialog_open: bool,
        outer_pop_open: bool,
        inner_pop_open: bool,
        dialog_clicks: usize,
        dialog_wheels: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut outer_layer = Vec::new();
        let mut inner_layer = Vec::new();

        // A non-modal popover anchored on the main page behind the modal dialog.
        let bg_pop = crate::Popover::new("bg-pop")
            .trigger(el().key("bg-trig").size(40.0, 20.0))
            .open(s.bg_pop_open)
            .on_close(|s: &mut S| s.bg_pop_open = false)
            .child(text("Background"))
            .build(&k, &mut layer);

        let inner_target = if s.shared_layer { &mut layer } else { &mut inner_layer };
        let inner_pop = crate::Popover::new("inner-pop")
            .trigger(el().key("inner-trig").size(60.0, 24.0))
            .open(s.inner_pop_open)
            .modal_wheel_outside(true)
            .on_close(|s: &mut S| s.inner_pop_open = false)
            .child(el().key("inner-body").size(80.0, 30.0).child(text("Inner")))
            .build(&k, inner_target);

        let outer_target = if s.shared_layer { &mut layer } else { &mut outer_layer };
        let outer_pop = crate::Popover::new("outer-pop")
            .trigger(el().key("outer-trig").size(60.0, 24.0))
            .open(s.outer_pop_open)
            .modal_wheel_outside(true)
            .on_close(|s: &mut S| s.outer_pop_open = false)
            .child(col().padding(8.0).child(inner_pop))
            .build(&k, outer_target);

        crate::Dialog::new("dlg", "Nested")
            .open(s.dialog_open)
            .width(360.0)
            .height(260.0)
            .on_close(|s: &mut S| s.dialog_open = false)
            .child(
                col()
                    .w_full()
                    .h_full()
                    .on_wheel(|s: &mut S, _, _| {
                        s.dialog_wheels += 1;
                        true
                    })
                    .child(outer_pop)
                    .child(el().w_full().h(120.0))
                    .child(
                        crate::Button::new("Dialog action")
                            .on_press(|s: &mut S| s.dialog_clicks += 1)
                            .build(&k)
                            .key("dlg-act"),
                    ),
            )
            .build(&k, &mut layer);

        if !s.shared_layer {
            layer.extend(outer_layer);
            layer.extend(inner_layer);
        }
        crate::root(col().w_full().h_full().padding(16.0).child(bg_pop), layer)
    }

    let click = |rt: &mut Runtime<S>, x: f32, y: f32| {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle_rt(rt);
    };

    for shared_layer in [false, true] {
        let mut rt = Runtime::new(
            S {
                shared_layer,
                bg_pop_open: true,
                dialog_open: true,
                outer_pop_open: true,
                inner_pop_open: true,
                dialog_clicks: 0,
                dialog_wheels: 0,
            },
            view,
            (800.0, 600.0),
            Env::new(true, 1.0),
        );
        settle_rt(&mut rt);

        // Nested dismissal unwinds innermost-first: inner -> outer -> dialog; background popover untouched.
        click(&mut rt, 10.0, 10.0);
        assert!(
            !rt.state.inner_pop_open && rt.state.outer_pop_open && rt.state.dialog_open && rt.state.bg_pop_open,
            "shared={shared_layer}: first click closes inner popover only"
        );

        click(&mut rt, 10.0, 10.0);
        assert!(
            !rt.state.outer_pop_open && rt.state.dialog_open && rt.state.bg_pop_open,
            "shared={shared_layer}: second click closes outer popover only"
        );

        // With dialog popovers closed, background popover's scrim stays inert behind the modal dialog.
        let r = find_target(&rt, "dlg-act");
        click(&mut rt, r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        assert_eq!(rt.state.dialog_clicks, 1, "shared={shared_layer}: background scrim must not block dialog");
        assert!(rt.state.bg_pop_open, "shared={shared_layer}: background popover stays open behind dialog");

        // Reopen both nested popovers and verify modal_wheel_outside(true) dismisses inner popover
        // (even when outer popover's backdrop scrim appears later in tree order under shared_layer).
        rt.update(|s, _| {
            s.outer_pop_open = true;
            s.inner_pop_open = true;
        });
        settle_rt(&mut rt);
        rt.wheel(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5, -40.0);
        settle_rt(&mut rt);
        assert!(!rt.state.inner_pop_open && rt.state.dialog_open, "shared={shared_layer}: wheel closes inner popover");

        // Close remaining outer popover with wheel and verify wheel forwards into dialog body.
        rt.wheel(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5, -40.0);
        settle_rt(&mut rt);
        assert!(!rt.state.outer_pop_open && rt.state.dialog_open, "shared={shared_layer}: wheel closes outer popover");
        assert!(rt.state.dialog_wheels >= 1, "shared={shared_layer}: wheel forwarded into dialog body");

        // Outside click now dismisses the dialog without closing the background popover.
        click(&mut rt, 10.0, 10.0);
        assert!(!rt.state.dialog_open && rt.state.bg_pop_open, "shared={shared_layer}: outside click closes dialog, not background popover");
    }
}

#[test]
fn styled_popover_supports_custom_content_key_and_aria_opt_out() {
    struct S {
        opt_out: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut pop = crate::Popover::new("p")
            .content_key("custom-panel")
            .trigger(crate::Button::new("Open").build(&k).key("btn"))
            .title("Info")
            .open(true);
        if s.opt_out {
            pop = pop.has_popup(None).controls(false);
        }
        let trig = pop.build(&k, &mut layer);
        crate::root(col().w_full().h_full().child(trig), layer)
    }
    let mut rt = Runtime::new(S { opt_out: false }, view, (320.0, 240.0), Env::new(true, 1.0));
    settle_rt(&mut rt);
    let tree = rt.accessibility_json();
    let btn = find_a11y(&tree, "btn").unwrap();
    assert_eq!(btn["hasPopup"], "dialog");
    assert_eq!(btn["controls"], rune::rune_json::json!(["custom-panel"]));
    rt.update(|s, _| s.opt_out = true);
    settle_rt(&mut rt);
    let tree = rt.accessibility_json();
    let btn = find_a11y(&tree, "btn").unwrap();
    assert!(btn["hasPopup"].is_null());
    assert!(btn["controls"].is_null());
}
