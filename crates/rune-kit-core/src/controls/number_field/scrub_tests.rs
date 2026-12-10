use rune::{
    Cursor, Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, Runtime, ScrollSpec, TouchPhase, col, el, row,
};

use super::{NumberField, NumberFieldState, ScrubPhase};
use crate::headless::number_field::{
    DEFAULT_SCRUB_RATE, NumberFieldSpec as Spec, ScrubContext, ScrubEffect, ScrubEvent, ScrubState,
    step_scrub as step,
};
use crate::Kit;

fn ctx<'a>(spec: Spec, rate: f32, value: Option<f64>, text: &'a str) -> ScrubContext<'a> {
    ScrubContext { spec, rate, current_value: value, current_text: text }
}

#[test]
fn machine_dead_zone_focuses_on_click_and_ignores_cancelled_or_vertical_pending() {
    let spec = Spec::normalized(None, None, 1.0, None, Some(0), false, true);
    let c = ctx(spec, DEFAULT_SCRUB_RATE, Some(10.0), "10");

    // Click within 3 pt dead zone focuses the editor and fires no scrub lifecycle.
    let mut s = ScrubState::Idle;
    assert!(step(&mut s, ScrubEvent::Down { point: [50.0, 20.0] }, c).is_empty());
    assert!(step(&mut s, ScrubEvent::Move { point: [52.5, 20.5], shift: false, alt: false }, c).is_empty());
    assert_eq!(
        step(&mut s, ScrubEvent::Up { point: [52.5, 20.5], cancelled: false, escaped: false }, c)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![ScrubEffect::FocusInput],
    );
    assert_eq!(s, ScrubState::Idle);

    // Cancelled pending press (e.g. vertical touch scroll handoff) neither scrubs nor focuses.
    assert!(step(&mut s, ScrubEvent::Down { point: [50.0, 20.0] }, c).is_empty());
    assert!(
        step(&mut s, ScrubEvent::Up { point: [50.0, 20.0], cancelled: true, escaped: false }, c).is_empty()
    );
    assert_eq!(s, ScrubState::Idle);

    // Pure vertical mouse drag > 3 pt without horizontal drag does not focus or scrub.
    assert!(step(&mut s, ScrubEvent::Down { point: [50.0, 20.0] }, c).is_empty());
    assert!(step(&mut s, ScrubEvent::Move { point: [50.0, 35.0], shift: false, alt: false }, c).is_empty());
    assert!(
        step(&mut s, ScrubEvent::Up { point: [50.0, 35.0], cancelled: false, escaped: false }, c).is_empty()
    );
    assert_eq!(s, ScrubState::Idle);
}

#[test]
fn machine_integrates_modifiers_without_jump_and_handles_lost_release_via_grip() {
    let spec = Spec::normalized(Some(-100.0), Some(100.0), 1.0, None, None, false, true);
    let c = ctx(spec, 4.0, Some(10.0), "10");
    let mut s = ScrubState::Idle;

    step(&mut s, ScrubEvent::Down { point: [100.0, 10.0] }, c);
    // Move +8 pt normal => +2 steps -> 12.0.
    let eff: Vec<_> = step(&mut s, ScrubEvent::Move { point: [108.0, 10.0], shift: false, alt: false }, c)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![ScrubEffect::Began(10.0), ScrubEffect::Changed(12.0)]);

    // Hold Shift (10x), move +4 pt => +10 steps -> 22.0 (no jump from total displacement!).
    let eff: Vec<_> = step(&mut s, ScrubEvent::Move { point: [112.0, 10.0], shift: true, alt: false }, c)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![ScrubEffect::Changed(22.0)]);

    // Switch to Alt (0.1x), move +8 pt => +0.2 -> 22.2 (no jump!).
    let eff: Vec<_> = step(&mut s, ScrubEvent::Move { point: [120.0, 10.0], shift: false, alt: true }, c)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![ScrubEffect::Changed(22.2)]);

    // Release Alt (1x), move +4 pt => +1.0 -> 23.2 (preserves fractional precision without jump!).
    let eff: Vec<_> = step(&mut s, ScrubEvent::Move { point: [124.0, 10.0], shift: false, alt: false }, c)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![ScrubEffect::Changed(23.2)]);

    // Lost release detected by Grip: first unheard pointer move is tolerated, second ends cleanly.
    assert!(step(&mut s, ScrubEvent::PointerMoved { point: [130.0, 10.0] }, c).is_empty());
    let eff: Vec<_> = step(&mut s, ScrubEvent::PointerMoved { point: [131.0, 10.0] }, c)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![ScrubEffect::Ended(23.2)]);
    assert_eq!(s, ScrubState::Idle);
}

#[test]
fn machine_escape_cancels_and_restores_empty_start_value() {
    let spec = Spec::normalized(Some(0.0), Some(50.0), 1.0, None, Some(0), false, true);
    let c = ctx(spec, 4.0, None, "");
    let mut s = ScrubState::Idle;

    step(&mut s, ScrubEvent::Down { point: [40.0, 10.0] }, c);
    let eff: Vec<_> = step(&mut s, ScrubEvent::Move { point: [56.0, 10.0], shift: false, alt: false }, c)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![ScrubEffect::Began(0.0), ScrubEffect::Changed(4.0)]);

    let eff: Vec<_> = step(&mut s, ScrubEvent::Up { point: [56.0, 10.0], cancelled: true, escaped: true }, c)
        .into_iter()
        .collect();
    assert_eq!(
        eff,
        vec![ScrubEffect::Cancelled {
            start_numeric: 0.0,
            restore_value: None,
            restore_text: String::new(),
            changed: true,
        }],
    );
    assert_eq!(s, ScrubState::Idle);
}

fn find_rect<S: 'static>(rt: &Runtime<S>, suffix: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("no element ending with {suffix:?}"))
        .rect
}

fn center(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

#[test]
fn prefix_scrub_rate_clamping_decimals_cursor_and_lifecycle() {
    struct S {
        nf: NumberFieldState,
        events: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().padding(20.0).child(
            NumberField::new(&s.nf)
                .label("X")
                .prefix("X")
                .step(0.1)
                .range(-1.0..=1.0)
                .decimals(1)
                .scrub(true)
                .scrub_rate(5.0)
                .on_edit(|s: &mut S| &mut s.nf)
                .on_scrub(|s: &mut S, v, phase, _| s.events.push((v, phase)))
                .build(&k)
                .key("x-field"),
        )
    }

    let mut rt = Runtime::new(
        S { nf: NumberFieldState::new(Some(0.0)), events: Vec::new() },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let prefix_rect = find_rect(&rt, "x-field/value/prefix");
    let (px, py) = center(prefix_rect);

    // Hovering prefix shows ResizeEw; hovering the input shows Text.
    rt.pointer_move(px, py);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), Cursor::ResizeEw, "hovering scrub prefix must show ResizeEw");

    let input_rect = find_rect(&rt, "x-field/value/input");
    let (ix, iy) = center(input_rect);
    rt.pointer_move(ix, iy);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), Cursor::Text, "prefix-only scrub keeps Text cursor over digits");

    // Drag right by +15 pt (3 steps * 0.1 = 0.3), moving outside the box vertically too.
    rt.pointer_move(px, py);
    rt.pointer_down(px, py);
    rt.pointer_move(px + 15.0, py + 60.0);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), Cursor::ResizeEw, "ResizeEw must persist while dragging outside field");
    assert_eq!(rt.state.nf.value(), Some(0.3));
    assert_eq!(rt.state.nf.text(), "0.3");

    // Drag far right to test max clamping (1.0), then further right (no duplicate Changed).
    rt.pointer_move(px + 200.0, py + 60.0);
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(1.0));
    let count_at_max = rt.state.events.len();
    rt.pointer_move(px + 240.0, py + 60.0);
    rt.frame(0.0);
    assert_eq!(rt.state.events.len(), count_at_max, "clamped move without value change must not emit Changed");

    // Drag left by -10 pt (2 steps) -> 0.8 immediately from clamped 1.0.
    rt.pointer_move(px + 230.0, py + 60.0);
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(0.8));

    // Release emits exactly one Ended.
    rt.pointer_up(px + 230.0, py + 60.0);
    rt.frame(0.0);
    assert_eq!(
        rt.state.events,
        vec![
            (0.0, ScrubPhase::Began),
            (0.3, ScrubPhase::Changed),
            (1.0, ScrubPhase::Changed),
            (0.8, ScrubPhase::Changed),
            (0.8, ScrubPhase::Ended),
        ],
    );
    assert!(!rt.state.nf.is_focused(), "scrubbing must not focus the editor");
}

#[test]
fn scrub_escape_restores_starting_value_and_fires_cancelled() {
    struct S {
        nf: NumberFieldState,
        events: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().padding(20.0).child(
            NumberField::new(&s.nf)
                .prefix("X")
                .step(1.0)
                .decimals(0)
                .scrub(true)
                .on_edit(|s: &mut S| &mut s.nf)
                .on_scrub(|s: &mut S, v, phase, _| s.events.push((v, phase)))
                .build(&k)
                .key("x-field"),
        )
    }

    let mut rt = Runtime::new(
        S { nf: NumberFieldState::new(Some(25.0)), events: Vec::new() },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let (px, py) = center(find_rect(&rt, "x-field/value/prefix"));
    rt.pointer_down(px, py);
    rt.pointer_move(px + 20.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(30.0));

    // Press Escape during drag: restores 25.0 and emits Cancelled.
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(25.0));
    assert_eq!(rt.state.nf.text(), "25");
    assert_eq!(
        rt.state.events,
        vec![
            (25.0, ScrubPhase::Began),
            (30.0, ScrubPhase::Changed),
            (25.0, ScrubPhase::Cancelled),
        ],
    );

    // Subsequent mouse up after Escape does nothing.
    rt.pointer_up(px + 20.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.events.len(), 3);
}

#[test]
fn scrub_shift_10x_and_alt_0_1x_mid_drag_without_jump() {
    struct S {
        nf: NumberFieldState,
        events: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().padding(20.0).child(
            NumberField::new(&s.nf)
                .prefix("X")
                .step(1.0)
                .scrub(true)
                .scrub_rate(4.0)
                .on_edit(|s: &mut S| &mut s.nf)
                .on_scrub(|s: &mut S, v, phase, _| s.events.push((v, phase)))
                .build(&k)
                .key("x-field"),
        )
    }

    let mut rt = Runtime::new(
        S { nf: NumberFieldState::new(Some(0.0)), events: Vec::new() },
        view,
        (360.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let (px, py) = center(find_rect(&rt, "x-field/value/prefix"));
    rt.pointer_down(px, py);
    // +8 pt normal => +2.0
    rt.pointer_move(px + 8.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(2.0));

    // Hold Shift mid-drag, +4 pt => +10.0 -> 12.0 (no jump)
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.pointer_move(px + 12.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(12.0));

    // Switch to Alt mid-drag, +12 pt => +0.3 -> 12.3 (no jump)
    rt.physical_input(PhysicalInput::Modifiers(Mods { alt: true, ..Mods::default() }));
    rt.pointer_move(px + 24.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(12.3));

    // Release modifiers mid-drag, +4 pt => +1.0 -> 13.3 (no jump)
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.pointer_move(px + 28.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(13.3));

    rt.pointer_up(px + 28.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.events.last(), Some(&(13.3, ScrubPhase::Ended)));
}

#[test]
fn click_within_dead_zone_focuses_field_without_scrubbing() {
    struct S {
        nf: NumberFieldState,
        events: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().padding(20.0).child(
            NumberField::new(&s.nf)
                .prefix("X")
                .scrub(true)
                .on_edit(|s: &mut S| &mut s.nf)
                .on_scrub(|s: &mut S, v, phase, _| s.events.push((v, phase)))
                .build(&k)
                .key("x-field"),
        )
    }

    let mut rt = Runtime::new(
        S { nf: NumberFieldState::new(Some(42.0)), events: Vec::new() },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.state.nf.is_focused());

    let (px, py) = center(find_rect(&rt, "x-field/value/prefix"));
    rt.pointer_down(px, py);
    rt.pointer_move(px + 2.0, py);
    rt.pointer_up(px + 2.0, py);
    rt.frame(0.0);

    assert!(rt.state.nf.is_focused(), "click within 3 pt dead zone must focus editor");
    assert_eq!(rt.state.nf.value(), Some(42.0));
    assert!(rt.state.events.is_empty(), "click within dead zone must fire no scrub events");
}

#[test]
fn scrub_whole_field_and_no_prefix_default_scrub_only_while_unfocused() {
    struct S {
        no_prefix: NumberFieldState,
        with_prefix: NumberFieldState,
        events: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(20.0)
            .gap(12.0)
            .child(
                NumberField::new(&s.no_prefix)
                    .label("Opacity")
                    .step(1.0)
                    .decimals(0)
                    .scrub(true)
                    .scrub_rate(4.0)
                    .on_edit(|s: &mut S| &mut s.no_prefix)
                    .on_scrub(|s: &mut S, v, phase, _| s.events.push((v, phase)))
                    .build(&k)
                    .key("no-prefix"),
            )
            .child(
                NumberField::new(&s.with_prefix)
                    .label("X")
                    .prefix("X")
                    .step(1.0)
                    .decimals(0)
                    .scrub(true)
                    .scrub_whole_field(true)
                    .scrub_rate(4.0)
                    .on_edit(|s: &mut S| &mut s.with_prefix)
                    .build(&k)
                    .key("with-prefix"),
            )
    }

    let mut rt = Runtime::new(
        S {
            no_prefix: NumberFieldState::new(Some(10.0)),
            with_prefix: NumberFieldState::new(Some(1234.0)),
            events: Vec::new(),
        },
        view,
        (320.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. `.scrub(true)` with no prefix defaults to unfocused whole-field scrubbing.
    let (nx, ny) = center(find_rect(&rt, "no-prefix/value/input"));
    rt.pointer_move(nx, ny);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), Cursor::ResizeEw, "unfocused scrub-without-prefix shows ResizeEw");

    rt.pointer_down(nx, ny);
    rt.pointer_move(nx + 20.0, ny);
    rt.pointer_up(nx + 20.0, ny);
    rt.frame(0.0);
    assert_eq!(rt.state.no_prefix.value(), Some(15.0));
    assert!(!rt.state.no_prefix.is_focused());

    // Click without movement focuses `no-prefix`.
    rt.pointer_down(nx, ny);
    rt.pointer_up(nx, ny);
    rt.frame(0.0);
    assert!(rt.state.no_prefix.is_focused(), "click without movement must focus whole-field scrub");

    // Once focused, dragging inside the field selects/interacts with text instead of scrubbing.
    rt.state.events.clear();
    rt.pointer_move(nx, ny);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), Cursor::Text, "focused whole-field scrub restores Text cursor over digits");
    rt.pointer_down(nx - 20.0, ny);
    rt.pointer_move(nx + 20.0, ny);
    rt.pointer_up(nx + 20.0, ny);
    rt.frame(0.0);
    assert_eq!(rt.state.no_prefix.value(), Some(15.0), "dragging while focused must not scrub");
    assert!(rt.state.events.is_empty());

    // 2. `.prefix("X").scrub(true).scrub_whole_field(true)`: unfocused drags anywhere on field,
    // focused lets digits be selected while prefix still scrubs!
    let (wx, wy) = center(find_rect(&rt, "with-prefix/value/input"));
    rt.pointer_down(wx, wy);
    rt.pointer_move(wx + 12.0, wy);
    rt.pointer_up(wx + 12.0, wy);
    rt.frame(0.0);
    assert_eq!(rt.state.with_prefix.value(), Some(1237.0));
    assert!(!rt.state.with_prefix.is_focused());

    // Click to focus `with-prefix`.
    rt.pointer_down(wx, wy);
    rt.pointer_up(wx, wy);
    rt.frame(0.0);
    assert!(rt.state.with_prefix.is_focused());

    // While focused, dragging the digits does NOT scrub.
    rt.pointer_down(wx - 10.0, wy);
    rt.pointer_move(wx + 20.0, wy);
    rt.pointer_up(wx + 20.0, wy);
    rt.frame(0.0);
    assert_eq!(rt.state.with_prefix.value(), Some(1237.0));

    // While focused, dragging the prefix STILL scrubs!
    let (px, py) = center(find_rect(&rt, "with-prefix/value/prefix"));
    rt.pointer_move(px, py);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), Cursor::ResizeEw, "prefix handle stays scrubbable while focused");
    rt.pointer_down(px, py);
    rt.pointer_move(px + 8.0, py);
    rt.pointer_up(px + 8.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.with_prefix.value(), Some(1239.0));
}

#[test]
fn scrub_fallback_calls_on_change_during_drag_and_on_commit_once_on_release() {
    struct S {
        nf: NumberFieldState,
        changes: Vec<Option<f64>>,
        commits: Vec<Option<f64>>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().padding(20.0).child(
            NumberField::new(&s.nf)
                .prefix("X")
                .step(1.0)
                .decimals(0)
                .scrub(true)
                .scrub_rate(4.0)
                .on_edit(|s: &mut S| &mut s.nf)
                .on_change(|s: &mut S, v| s.changes.push(v))
                .on_commit(|s: &mut S, v| s.commits.push(v))
                .build(&k)
                .key("x-field"),
        )
    }

    let mut rt = Runtime::new(
        S { nf: NumberFieldState::new(Some(10.0)), changes: Vec::new(), commits: Vec::new() },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let (px, py) = center(find_rect(&rt, "x-field/value/prefix"));
    rt.pointer_down(px, py);
    rt.pointer_move(px + 8.0, py);
    rt.frame(0.0);
    rt.pointer_move(px + 16.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.changes, vec![Some(12.0), Some(14.0)]);
    assert!(rt.state.commits.is_empty(), "on_commit must wait until release");

    rt.pointer_up(px + 16.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.commits, vec![Some(14.0)], "on_commit fires once on release");

    // Escape in fallback mode restores value via on_change and does NOT fire on_commit.
    rt.state.changes.clear();
    rt.state.commits.clear();
    rt.pointer_down(px, py);
    rt.pointer_move(px + 12.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(17.0));
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(14.0));
    assert_eq!(rt.state.changes, vec![Some(17.0), Some(14.0)]);
    assert!(rt.state.commits.is_empty(), "Escape must not fire on_commit");
}

#[test]
fn scrub_lost_pointer_release_fires_ended_and_keeps_value() {
    struct S {
        nf: NumberFieldState,
        events: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().padding(20.0).child(
            NumberField::new(&s.nf)
                .prefix("X")
                .step(1.0)
                .decimals(0)
                .scrub(true)
                .scrub_rate(4.0)
                .on_edit(|s: &mut S| &mut s.nf)
                .on_scrub(|s: &mut S, v, phase, _| s.events.push((v, phase)))
                .build(&k)
                .key("x-field"),
        )
    }

    let mut rt = Runtime::new(
        S { nf: NumberFieldState::new(Some(5.0)), events: Vec::new() },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let (px, py) = center(find_rect(&rt, "x-field/value/prefix"));
    rt.pointer_down(px, py);
    rt.pointer_move(px + 16.0, py);
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(9.0));

    // Window loses focus mid-drag -> ends cleanly with Ended (not Cancelled).
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.nf.value(), Some(9.0));
    assert_eq!(
        rt.state.events,
        vec![
            (5.0, ScrubPhase::Began),
            (9.0, ScrubPhase::Changed),
            (9.0, ScrubPhase::Ended),
        ],
    );
}

#[test]
fn touch_horizontal_drag_scrubs_and_vertical_swipe_pans_scroll_view() {
    struct S {
        nf: NumberFieldState,
        events: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .key("scroller")
            .size(260.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .w_full()
                    .padding(16.0)
                    .gap(16.0)
                    .child(
                        NumberField::new(&s.nf)
                            .prefix("X")
                            .step(1.0)
                            .decimals(0)
                            .scrub(true)
                            .scrub_rate(4.0)
                            .on_edit(|s: &mut S| &mut s.nf)
                            .on_scrub(|s: &mut S, v, phase, _| s.events.push((v, phase)))
                            .build(&k)
                            .key("x-field"),
                    )
                    .child(el().w_full().h(600.0)),
            )
    }

    let mut rt = Runtime::new(
        S { nf: NumberFieldState::new(Some(10.0)), events: Vec::new() },
        view,
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let (px, py) = center(find_rect(&rt, "x-field/value/prefix"));

    // 1. Vertical touch swipe starting on scrub handle pans the scroll view and does NOT scrub.
    let y0 = find_rect(&rt, "x-field")[1];
    rt.touch(1, TouchPhase::Started, px, py, 0.0);
    for i in 1..=5 {
        rt.touch(1, TouchPhase::Moved, px + i as f32, py - 15.0 * i as f32, i as f64 * 0.01);
    }
    rt.touch(1, TouchPhase::Ended, px + 5.0, py - 75.0, 0.06);
    rt.frame(1.0 / 60.0);
    let y1 = find_rect(&rt, "x-field")[1];
    assert!(y1 < y0 - 40.0, "vertical touch swipe must pan enclosing scroll view: before={y0}, after={y1}");
    assert_eq!(rt.state.nf.value(), Some(10.0), "vertical touch swipe must not scrub");
    assert!(rt.state.events.is_empty());
    assert!(!rt.state.nf.is_focused());

    // Reset scroll back to top and test horizontal touch drag.
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 0.0));
    rt.frame(0.1);
    let (px, py) = center(find_rect(&rt, "x-field/value/prefix"));
    let y_before = find_rect(&rt, "x-field")[1];
    rt.touch(2, TouchPhase::Started, px, py, 0.20);
    rt.touch(2, TouchPhase::Moved, px + 40.0, py + 2.0, 0.22);
    rt.touch(2, TouchPhase::Ended, px + 40.0, py + 2.0, 0.24);
    rt.frame(1.0 / 60.0);
    let y_after = find_rect(&rt, "x-field")[1];
    assert!((y_after - y_before).abs() < 1.0, "horizontal touch scrub must not pan scroll view");
    assert_eq!(rt.state.nf.value(), Some(20.0));
    assert_eq!(rt.state.events.first(), Some(&(10.0, ScrubPhase::Began)));
    assert_eq!(rt.state.events.last(), Some(&(20.0, ScrubPhase::Ended)));
}

#[test]
fn scrub_disabled_and_read_only_do_not_scrub_and_target_is_a11y_hidden() {
    struct S {
        dis: NumberFieldState,
        ro: NumberFieldState,
        live: NumberFieldState,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        row()
            .padding(16.0)
            .gap(12.0)
            .child(
                NumberField::new(&s.dis)
                    .label("Disabled")
                    .prefix("D")
                    .scrub(true)
                    .disabled(true)
                    .on_edit(|s: &mut S| &mut s.dis)
                    .build(&k)
                    .key("dis"),
            )
            .child(
                NumberField::new(&s.ro)
                    .label("ReadOnly")
                    .prefix("R")
                    .scrub(true)
                    .read_only(true)
                    .on_edit(|s: &mut S| &mut s.ro)
                    .build(&k)
                    .key("ro"),
            )
            .child(
                NumberField::new(&s.live)
                    .label("Live")
                    .scrub(true)
                    .on_edit(|s: &mut S| &mut s.live)
                    .build(&k)
                    .key("live"),
            )
    }

    let mut rt = Runtime::new(
        S {
            dis: NumberFieldState::new(Some(1.0)),
            ro: NumberFieldState::new(Some(2.0)),
            live: NumberFieldState::new(Some(3.0)),
        },
        view,
        (600.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for (path, key) in [("dis/value/prefix", "dis"), ("ro/value/prefix", "ro")] {
        let (x, y) = center(find_rect(&rt, path));
        rt.pointer_move(x, y);
        rt.frame(0.0);
        assert_ne!(rt.cursor(), Cursor::ResizeEw, "{key} must not show ResizeEw");
        rt.pointer_down(x, y);
        rt.pointer_move(x + 40.0, y);
        rt.pointer_up(x + 40.0, y);
        rt.frame(0.0);
    }
    assert_eq!(rt.state.dis.value(), Some(1.0));
    assert_eq!(rt.state.ro.value(), Some(2.0));

    // A11y tree exposes the SpinButton without exposing the scrub overlay or prefix handles.
    let a11y = rt.accessibility_json().to_string();
    assert_eq!(a11y.matches(r#""spin-button""#).count(), 3, "every NumberField keeps its spin-button role: {a11y}");
    assert!(!a11y.contains(r#""scrub""#), "scrub overlay must be a11y_hidden: {a11y}");
    assert!(!a11y.contains(r#""prefix""#), "scrub prefix handle must be a11y_hidden: {a11y}");}
