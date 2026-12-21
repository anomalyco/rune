//! Press-on-arrival and dismissal-target tests for tooltips (`Event::Dismiss`, `suppress_at`,
//! `dismiss_help_fading`, and `button_down_with_primary`).

use super::{Delays, Effect, Event, Target, Tip, step, suppress_at};
use crate::{
    Cx, El, Env, HelpLook, Key, KeyEvent, Link, Mods, PointerButton, PointerKind, Runtime, Span,
    TextEdit, TextStyle, TouchPhase, col, el, rich, text, text_input,
};

#[derive(Default)]
struct State {
    forced_a: bool,
    edit: TextEdit,
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    cx.help_look(HelpLook::system(true).delay(0.5).skip_delay(0.5).fade(0.0, 0.2, 0.96));
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let links = text("alpha beta")
        .key("links")
        .font(style)
        .link(Link::new(0..5, "https://example.com/a").help("Alpha link tip"))
        .link(Link::new(6..10, "https://example.com/b").help("Beta link tip"))
        .on_link(|_: &mut State, _, _| {});
    let diag = rich("lead span tail", vec![Span::new(5, 9)])
        .key("diag")
        .font(style)
        .text_help(5..9, "Range tip");
    let field = el()
        .key("field-wrap")
        .size(160.0, 28.0)
        .padding(4.0)
        .help("Field tip")
        .child(
            text_input(&s.edit, style)
                .single_line()
                .key("field")
                .w(140.0)
                .on_edit(|s: &mut State| &mut s.edit),
        );
    col()
        .size(400.0, 260.0)
        .gap(6.0)
        .child(
            el().key("a")
                .size(160.0, 30.0)
                .help("Tip A")
                .help_open(s.forced_a)
                .on_press(|_: &mut State| {})
                .child(el().key("a-child").size(80.0, 20.0).on_press(|_: &mut State| {})),
        )
        .child(
            el().key("b")
                .size(160.0, 30.0)
                .help("Tip B")
                .on_press(|s: &mut State| s.forced_a = false),
        )
        .child(links)
        .child(diag)
        .child(field)
}

fn setup() -> Runtime<State> {
    let mut rt = Runtime::new(State::default(), view, (400.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn node_idx(rt: &Runtime<State>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn mid(r: [f32; 4]) -> (f32, f32) {
    ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5)
}

fn center(rt: &Runtime<State>, key: &str) -> (f32, f32) {
    mid(rt.drawn_box(node_idx(rt, key)))
}

fn empty() -> (f32, f32) {
    (360.0, 230.0)
}

fn settle_past_delay(rt: &mut Runtime<State>) {
    rt.frame(0.0);
    rt.frame(1.0);
}

fn tip(rt: &Runtime<State>) -> Option<&str> {
    rt.help_tooltip().map(|(t, _)| t)
}

fn hover_open(rt: &mut Runtime<State>, x: f32, y: f32, expected: &str) {
    rt.pointer_move(x, y);
    rt.frame(0.01);
    rt.frame(0.6);
    assert_eq!(tip(rt), Some(expected));
}

#[test]
fn suppress_at_handles_idle_warm_open_and_none_transitions() {
    let delays = Delays { open: 0.5, skip: 0.5 };
    let a = Target { path: "a".into(), link: None };
    let b = Target { path: "b".into(), link: None };

    let mut tip = Tip::Idle;
    assert!(step(&mut tip, Event::Dismiss(None), delays).is_empty());
    assert_eq!(tip, Tip::Idle);
    assert!(step(&mut tip, Event::Dismiss(Some(a.clone())), delays).is_empty());
    assert_eq!(tip, Tip::Suppressed { target: a.clone() });

    // None over an active target clears to Idle so returning to it opens again; FadeOut fires on Open.
    assert!(suppress_at(&mut tip, None).is_empty());
    assert_eq!(tip, Tip::Idle);

    tip = Tip::Warm { until: 3.0 };
    assert!(suppress_at(&mut tip, None).is_empty());
    assert_eq!(tip, Tip::Warm { until: 3.0 });
    assert!(suppress_at(&mut tip, Some(b.clone())).is_empty());
    assert_eq!(tip, Tip::Suppressed { target: b.clone() });

    tip = Tip::Open { target: a.clone(), since: 1.0 };
    let fx: Vec<_> = step(&mut tip, Event::Dismiss(Some(b.clone())), delays).into_iter().collect();
    assert_eq!(fx, [Effect::FadeOut]);
    assert_eq!(tip, Tip::Suppressed { target: b });

    tip = Tip::Open { target: a, since: 1.0 };
    let fx: Vec<_> = step(&mut tip, Event::Dismiss(None), delays).into_iter().collect();
    assert_eq!(fx, [Effect::FadeOut]);
    assert_eq!(tip, Tip::Idle);
}

#[test]
fn primary_secondary_middle_and_pen_press_on_arrival_suppress_tooltip() {
    // Direct primary down + frame while held + up (no prior pointer_move).
    let mut rt = setup();
    let (ax, ay) = center(&rt, "a");
    rt.pointer_down(ax, ay);
    rt.frame(0.0);
    rt.pointer_up(ax, ay);
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(tip(&rt), None, "direct primary tap must keep tooltip hidden");

    // Same-frame pointer_move + pointer_down.
    let mut rt = setup();
    let (ax, ay) = center(&rt, "a");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None, "same-frame move+down must keep tooltip hidden");

    // Secondary button press on arrival.
    let mut rt = setup();
    let (ax, ay) = center(&rt, "a");
    rt.secondary_down(ax, ay);
    rt.frame(0.0);
    rt.secondary_up(ax, ay);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None, "secondary press on arrival must keep tooltip hidden");

    // Middle button press on arrival.
    let mut rt = setup();
    let (ax, ay) = center(&rt, "a");
    rt.button_down(ax, ay, PointerButton::Middle);
    rt.frame(0.0);
    rt.button_up(ax, ay, PointerButton::Middle);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None, "middle press on arrival must keep tooltip hidden");

    // Pen press on arrival.
    let mut rt = setup();
    let (ax, ay) = center(&rt, "a");
    rt.pointer_down_with(ax, ay, PointerKind::Pen, 7, None);
    rt.frame(0.0);
    rt.pointer_up_with(ax, ay, PointerKind::Pen, 7, None);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None, "pen press on arrival must keep tooltip hidden");

    // Linux primary-selection middle paste inside a text field with a tooltip must still suppress it.
    let mut rt = setup();
    let (fx, fy) = center(&rt, "field");
    {
        let (core, mut app) = rt.split_mut();
        core.button_down_with_primary(&mut app, fx, fy, PointerButton::Middle, true);
    }
    assert!(rt.core_mut().edit.primary.paste.take().is_some(), "expected primary paste early return");
    rt.button_up(fx, fy, PointerButton::Middle);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None, "middle-click primary paste must suppress tooltip");
}

#[test]
fn sequential_taps_and_open_or_warm_same_frame_switch_press_suppress_new_target() {
    let mut rt = setup();
    let (ax, ay) = center(&rt, "a");
    let (bx, by) = center(&rt, "b");
    let (ex, ey) = empty();

    // Sequential taps: tap("a") then tap("b").
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None);

    // Leave to empty, re-enter "a": opens "Tip A".
    rt.pointer_move(ex, ey);
    rt.frame(0.01);
    rt.frame(0.6);
    hover_open(&mut rt, ax, ay, "Tip A");

    // While "a" is Open, same-frame move + press "b" fades out "a" and keeps "b" suppressed.
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    assert!(rt.core().pointer.help.leaving.is_some(), "open Tip A must fade out");
    assert_eq!(tip(&rt), None);
    rt.pointer_up(bx, by);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None, "pressed Tip B must stay suppressed");

    // Enter Warm state after leaving open "a" (past 0.2 s exit fade, within 0.5 s skip delay),
    // press empty (stays Warm), then same-frame move+press "b".
    hover_open(&mut rt, ax, ay, "Tip A");
    rt.pointer_move(ex, ey);
    rt.frame(0.01);
    rt.frame(0.25);
    assert!(rt.core().pointer.help.leaving.is_none());
    assert!(matches!(rt.core().pointer.help.state, Tip::Warm { .. }));
    rt.pointer_down(ex, ey);
    rt.pointer_up(ex, ey);
    assert!(matches!(rt.core().pointer.help.state, Tip::Warm { .. }), "pressing empty preserves Warm");
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    assert!(rt.core().pointer.help.leaving.is_none());
    rt.pointer_up(bx, by);
    rt.frame(0.01);
    assert_eq!(tip(&rt), None, "pressing B while Warm must not skip-open B");
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None);

    // Pressing empty while "a" is Open clears to Idle so returning to "a" re-arms it.
    rt.pointer_move(ex, ey);
    rt.frame(0.6);
    hover_open(&mut rt, ax, ay, "Tip A");
    rt.pointer_move(ex, ey);
    rt.pointer_down(ex, ey);
    assert!(rt.core().pointer.help.leaving.is_some());
    assert_eq!(rt.core().pointer.help.state, Tip::Idle);
    rt.pointer_up(ex, ey);
    hover_open(&mut rt, ax, ay, "Tip A");
}

#[test]
fn child_link_and_text_help_press_on_arrival_and_rearm_rules() {
    let mut rt = setup();
    let (cx, cy) = center(&rt, "a-child");
    let (ax, ay) = center(&rt, "a");
    let (bx, by) = center(&rt, "b");
    let (ex, ey) = empty();

    // Pressing a child inside a .help(...) parent suppresses the parent's tooltip.
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None);

    // Moving from pressed "a" to sibling "b" opens "b".
    hover_open(&mut rt, bx, by, "Tip B");

    // Pressing "a", leaving to empty space, and re-entering "a" re-arms "a".
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None);
    rt.pointer_move(ex, ey);
    rt.frame(0.01);
    hover_open(&mut rt, ax, ay, "Tip A");

    // Pressing empty background then moving onto "b" opens "b".
    rt.pointer_down(ex, ey);
    rt.pointer_up(ex, ey);
    rt.frame(0.6);
    hover_open(&mut rt, bx, by, "Tip B");

    // Pressing a Link::help span on arrival suppresses it.
    let links_i = node_idx(&rt, "links");
    let link_boxes = rt.link_boxes(links_i, rt.drawn_box(links_i));
    let (lx, ly) = mid(link_boxes.iter().find(|&&(k, _)| k == 0).unwrap().1);
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None, "pressed Link::help must stay suppressed");

    // Pressing an El::text_help range on arrival suppresses it.
    let diag_i = node_idx(&rt, "diag");
    let text_boxes = rt.core().text_help_boxes(diag_i, rt.drawn_box(diag_i));
    let (tx, ty) = mid(text_boxes[0].1);
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None, "pressed El::text_help must stay suppressed");
}

#[test]
fn touch_tap_and_forced_help_sibling_click_behave_cleanly() {
    // Finger touch tap leaves no tooltip open after lift and dismisses a previously open tooltip.
    let mut rt = setup();
    let (ax, ay) = center(&rt, "a");
    let (bx, by) = center(&rt, "b");
    rt.touch(1, TouchPhase::Started, ax, ay, 0.0);
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Ended, ax, ay, 0.05);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None, "finger tap must not leave a tooltip open");

    hover_open(&mut rt, ax, ay, "Tip A");
    rt.touch(2, TouchPhase::Started, bx, by, 1.0);
    assert_eq!(tip(&rt), None, "finger tap must dismiss previously open tooltip");
    rt.touch(2, TouchPhase::Ended, bx, by, 1.05);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None);

    // Clicking "b" while "a" has .help_open(true) suppresses "b" even when a frame runs between
    // down and up (so Over::Forced(a) does not wipe out b's suppression or skip-open b via Warm).
    let (ex, ey) = empty();
    let mut rt = setup();
    rt.update(|s, _| s.forced_a = true);
    rt.frame(0.0);
    assert_eq!(tip(&rt), Some("Tip A"));
    rt.pointer_down(bx, by);
    assert!(
        matches!(&rt.core().pointer.help.state, Tip::Suppressed { target } if target.path.ends_with("b")),
        "expected Tip::Suppressed for b, got {:?}",
        rt.core().pointer.help.state,
    );
    rt.frame(0.0);
    assert_eq!(tip(&rt), Some("Tip A"), "forced a stays open while still held open");
    rt.pointer_up(bx, by);
    rt.frame(0.01);
    assert_eq!(tip(&rt), None, "b must not skip-open within warm skip_delay when forced a closes");
    assert!(rt.core().pointer.help.leaving.is_some(), "closing forced a must fade out");
    assert!(
        matches!(&rt.core().pointer.help.state, Tip::Suppressed { target } if target.path.ends_with("b")),
        "expected Tip::Suppressed for b after forced a closes, got {:?}",
        rt.core().pointer.help.state,
    );
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None, "b must stay suppressed past help_delay while pointer remains");
    rt.pointer_move(ex, ey);
    rt.frame(0.01);
    hover_open(&mut rt, bx, by, "Tip B");

    // If forced "a" clears while "b" is still held down (captured), "b" stays suppressed; leaving
    // "b" during a forced frame marks help_changes and clears the stashed suppression.
    let mut rt = setup();
    rt.update(|s, _| s.forced_a = true);
    rt.frame(0.0);
    rt.pointer_down(bx, by);
    rt.frame(0.0);
    rt.frame(0.01);
    rt.update(|s, _| s.forced_a = false);
    rt.frame(0.01);
    assert_eq!(tip(&rt), None, "b stays hidden when forced a clears mid-hold");
    rt.pointer_up(bx, by);
    settle_past_delay(&mut rt);
    assert_eq!(tip(&rt), None);

    let mut rt = setup();
    rt.update(|s, _| s.forced_a = true);
    rt.frame(0.0);
    rt.pointer_down(bx, by);
    rt.frame(0.0);
    assert!(!rt.core().help_changes());
    rt.pointer_move(ex, ey);
    assert!(rt.core().help_changes(), "leaving b under forced a must schedule a frame to clear suppression");
    rt.frame(0.01);
    rt.pointer_up(ex, ey);
    rt.update(|s, _| s.forced_a = false);
    rt.frame(0.6);
    hover_open(&mut rt, bx, by, "Tip B");
}

#[test]
fn keyboard_focus_suppression_survives_forced_help_while_pointer_is_over_empty_space() {
    fn focus_view(forced_a: &bool, cx: &mut Cx<bool>) -> El {
        cx.help_look(HelpLook::system(true).delay(0.5).skip_delay(0.5).fade(0.0, 0.2, 0.96).on_focus(true));
        col()
            .size(400.0, 200.0)
            .gap(6.0)
            .child(el().key("a").size(120.0, 30.0).help("Tip A").help_open(*forced_a))
            .child(el().key("b").size(120.0, 30.0).focusable(true).help("Tip B"))
            .child(el().key("c").size(120.0, 30.0).focusable(true).help("Tip C"))
    }
    let key = |rt: &mut Runtime<bool>, k: Key, shift: bool| {
        rt.key(KeyEvent { key: k, mods: Mods { shift, ..Default::default() } });
    };
    fn tip_of(rt: &Runtime<bool>) -> Option<&str> { rt.help_tooltip().map(|(t, _)| t) }
    let mut rt = Runtime::new(false, focus_view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (ex, ey) = (360.0, 170.0);
    let c_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("c")).unwrap();
    let (cx, cy) = mid(rt.drawn_box(c_idx));

    // Place pointer on empty space and keyboard-focus "b".
    rt.pointer_move(ex, ey);
    key(&mut rt, Key::Tab, false);
    rt.frame(0.01);
    assert_eq!(tip_of(&rt), Some("Tip B"));

    // Force "a" open, dismiss via Escape while pointer stays over empty space, and step a frame.
    rt.update(|f, _| *f = true);
    rt.frame(0.01);
    assert_eq!(tip_of(&rt), Some("Tip A"));
    key(&mut rt, Key::Escape, false);
    assert!(matches!(&rt.core().pointer.help.state, Tip::Suppressed { target } if target.path.ends_with("b")));
    rt.frame(0.0);
    assert_eq!(tip_of(&rt), Some("Tip A"));
    assert!(!rt.core().help_changes());

    // Closing forced "a" keeps "b" suppressed (no warm skip-open or immediate focus reopen).
    rt.update(|f, _| *f = false);
    rt.frame(0.01);
    assert_eq!(tip_of(&rt), None, "keyboard-focused b must stay suppressed after forced a closes");
    assert!(rt.core().pointer.help.leaving.is_some());
    assert!(matches!(&rt.core().pointer.help.state, Tip::Suppressed { target } if target.path.ends_with("b")));
    rt.frame(1.0);
    assert_eq!(tip_of(&rt), None);

    // Moving focus away to "c" and back to "b" re-arms "b".
    key(&mut rt, Key::Tab, false);
    rt.frame(0.01);
    assert_eq!(tip_of(&rt), Some("Tip C"));
    key(&mut rt, Key::Tab, true);
    rt.frame(0.01);
    assert_eq!(tip_of(&rt), Some("Tip B"));

    // Moving the pointer onto a different reachable help element ("c") while "a" is forced clears
    // the stashed keyboard suppression on "b", so returning to empty space and closing "a" re-arms "b".
    rt.update(|f, _| *f = true);
    rt.frame(0.01);
    key(&mut rt, Key::Escape, false);
    rt.frame(0.0);
    rt.pointer_move(cx, cy);
    assert!(rt.core().help_changes());
    rt.frame(0.01);
    rt.pointer_move(ex, ey);
    rt.update(|f, _| *f = false);
    rt.frame(0.01);
    assert_eq!(tip_of(&rt), Some("Tip B"));
}
