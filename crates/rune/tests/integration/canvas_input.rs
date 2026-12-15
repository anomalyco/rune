//! Canvas input: `on_wheel` ahead of scroll views, pinch, rotation and smart magnify in the
//! handler's own points, the middle button pressing and dragging elements that opt in, and key
//! releases.
use rune::{Cx, El, Env, GesturePhase, Ime, Key, KeyEvent, MagnifyEvent, Mods, Phase, PointerButton, RotateEvent, Runtime, ScrollSpec, TextEdit, TextStyle, Tx, WheelEvent, col, el, text_input};

#[derive(Default)]
struct S {
    /// The canvas takes wheel deltas (else it declines them).
    takes: bool,
    pan: (f32, f32),
    wheels: Vec<WheelEvent>,
    zoom: Vec<(f32, f32, f32)>,
    turns: Vec<f32>,
    smart: Vec<(f32, f32)>,
    drags: Vec<(Phase, PointerButton, f32, f32)>,
    presses: Vec<PointerButton>,
    plain_drags: usize,
    plain_presses: usize,
    ups: Vec<(&'static str, Key, Mods)>,
    space: bool,
    edit: TextEdit,
}

/// A 300 pt page that scrolls, holding a 200 pt canvas at (50, 50) and 600 pt of rows below.
fn view(s: &S, _: &mut Cx<S>) -> El {
    let canvas = el().key("canvas").w(200.0).h(200.0).ml(50.0).mt(50.0)
        .on_wheel(|s: &mut S, e, _| {
            s.wheels.push(e);
            if s.takes { s.pan.0 += e.dx; s.pan.1 += e.dy; }
            s.takes
        })
        .on_magnify(|s: &mut S, e, _| { s.zoom.push((e.delta, e.x, e.y)); true })
        .on_rotate(|s: &mut S, e, _| { s.turns.push(e.degrees); true })
        .on_smart_magnify(|s: &mut S, x, y, _| { s.smart.push((x, y)); true })
        .pointer_buttons([PointerButton::Middle, PointerButton::Back, PointerButton::Forward])
        .on_drag(|s: &mut S, d, tx| s.drags.push((d.phase, tx.button(), d.dx, d.dy)))
        .on_press(|s: &mut S, tx: &mut Tx| s.presses.push(tx.button()))
        .child(el().key("shape").w(40.0).h(40.0).focusable(true)
            .on_key_up(|s: &mut S, e, _| { s.ups.push(("shape", e.key.clone(), e.mods)); false }))
        .child(text_input(&s.edit, TextStyle::new(14.0, 400.0)).single_line().key("field").w(100.0).h(32.0)
            .on_edit(|s: &mut S| &mut s.edit));
    let plain = el().key("plain").w(100.0).h(40.0)
        .on_drag(|s: &mut S, _, _| s.plain_drags += 1)
        .on_press(|s: &mut S| s.plain_presses += 1);
    let rows = (0..15).fold(col().w_full().child(canvas).child(plain), |c, i| c.child(el().key(format!("row{i}")).w_full().h(40.0)));
    col().w_full().h_full()
        .on_key_up(|s: &mut S, e, _| {
            s.ups.push(("root", e.key.clone(), e.mods));
            let space = e.key == Key::Text(" ".into());
            if space { s.space = false; }
            space
        })
        .child(col().key("page").w_full().h(300.0).scroll(ScrollSpec { stick_bottom: false }).child(rows))
}

fn app(s: S) -> Runtime<S> {
    let mut rt = Runtime::new(s, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn y_of(rt: &Runtime<S>, key: &str) -> f32 {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key}")).rect[1]
}

/// A pause long enough that the next delta starts a new gesture.
fn new_gesture(rt: &mut Runtime<S>) { rt.frame(0.15); }

#[test]
fn a_wheel_handler_hears_deltas_before_the_scroll_view_around_it() {
    let mut rt = app(S { takes: true, ..S::default() });
    let cmd = Mods { cmd: true, ..Mods::default() };
    rt.wheel_event(WheelEvent::new(-10.0, -20.0).at(80.0, 90.0).mods(cmd).precise(true));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pan, (-10.0, -20.0));
    let e = rt.state.wheels[0];
    assert_eq!((e.x, e.y, e.mods, e.precise), (30.0, 40.0, cmd, true), "the pointer in the canvas's own points");
    assert_eq!(y_of(&rt, "canvas"), 50.0, "the page didn't scroll");

    // The gesture stays the canvas's when the pointer leaves it, as a scroll keeps its axis
    // (keeping the same modifiers; changing modifiers starts a new unphased gesture).
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(150.0, 280.0).mods(cmd));
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.pan.1, y_of(&rt, "canvas")), (-50.0, 50.0));

    // Off the canvas a new gesture scrolls the page, which the canvas never hears.
    new_gesture(&mut rt);
    let heard = rt.state.wheels.len();
    rt.wheel_xy(150.0, 280.0, 0.0, -30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.wheels.len(), y_of(&rt, "canvas")), (heard, 20.0));
}

#[test]
fn a_declined_delta_scrolls_and_the_gesture_stays_a_scroll() {
    let mut rt = app(S::default());
    rt.wheel_xy(150.0, 150.0, 0.0, -30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(y_of(&rt, "canvas"), 20.0, "the canvas declined it, so the page scrolled");
    assert_eq!(rt.state.wheels.len(), 1);
    // The page has the gesture now: the canvas, taking deltas again, doesn't hear the rest.
    rt.state.takes = true;
    rt.wheel_xy(150.0, 150.0, 0.0, -10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.wheels.len(), y_of(&rt, "canvas")), (1, 10.0));
    // Without phases, a delta wholly on the other axis (Shift + wheel) starts a new gesture.
    rt.wheel_xy(150.0, 150.0, -15.0, 0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.wheels.len(), rt.state.pan.0), (2, -15.0));
}

#[test]
fn momentum_follows_the_handler_that_took_the_gesture() {
    let mut rt = app(S { takes: true, ..S::default() });
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(150.0, 150.0).phase(GesturePhase::Began));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended));
    // Momentum begins at once, after the pointer moved off the canvas.
    rt.wheel_event(WheelEvent::new(0.0, -5.0).at(150.0, 280.0).phase(GesturePhase::Began));
    rt.frame(1.0 / 60.0);
    let phases: Vec<_> = rt.state.wheels.iter().map(|e| (e.phase, e.momentum, e.dy)).collect();
    assert_eq!(phases, [(GesturePhase::Began, false, -10.0), (GesturePhase::Ended, false, 0.0), (GesturePhase::Began, true, -5.0)]);
    assert_eq!((rt.state.pan.1, y_of(&rt, "canvas")), (-15.0, 50.0));
}

#[test]
fn pinch_rotation_and_smart_magnify_arrive_in_the_handlers_points() {
    let mut rt = app(S::default());
    rt.magnify_event(MagnifyEvent::new(0.25).at(70.0, 80.0));
    rt.rotate_event(RotateEvent::new(15.0).at(70.0, 80.0));
    rt.smart_magnify(100.0, 60.0);
    // Off the canvas nothing hears them.
    rt.magnify_event(MagnifyEvent::new(0.5).at(20.0, 20.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.zoom, [(0.25, 20.0, 30.0)]);
    assert_eq!(rt.state.turns, [15.0]);
    assert_eq!(rt.state.smart, [(50.0, 10.0)]);
}

#[test]
fn the_middle_button_drags_only_elements_that_take_it() {
    let mut rt = app(S::default());
    // Over the canvas's child, the canvas takes the middle button.
    rt.pointer_move(70.0, 70.0);
    rt.button_down(70.0, 70.0, PointerButton::Middle);
    rt.pointer_move(90.0, 100.0);
    rt.button_up(90.0, 100.0, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    let drags = &rt.state.drags;
    assert_eq!(drags.first(), Some(&(Phase::Down, PointerButton::Middle, 0.0, 0.0)));
    assert!(drags.contains(&(Phase::Move, PointerButton::Middle, 20.0, 30.0)));
    assert_eq!(drags.last(), Some(&(Phase::Up, PointerButton::Middle, 20.0, 30.0)));
    assert!(drags.iter().all(|d| d.1 == PointerButton::Middle));
    assert!(rt.state.presses.is_empty(), "a drag past the click slop suppresses on_press, as a primary drag does");

    // A middle click within slop presses it.
    rt.button_down(90.0, 100.0, PointerButton::Middle);
    rt.button_up(90.0, 100.0, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.presses, [PointerButton::Middle]);

    // A middle click outside it presses nothing (on Windows/Linux it latches page autoscroll,
    // which a key dismisses before the next press reaches the canvas).
    rt.button_down(20.0, 20.0, PointerButton::Middle);
    rt.button_up(20.0, 20.0, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.presses.len(), 1);
    if cfg!(any(target_os = "windows", target_os = "linux")) {
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }

    // The primary button presses it as before, as the primary.
    rt.pointer_down(150.0, 150.0);
    rt.pointer_up(150.0, 150.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.presses, [PointerButton::Middle, PointerButton::Primary]);

    // An element that didn't opt in never hears the middle, back or forward buttons.
    let (x, y) = rt.find("plain").unwrap();
    for button in [PointerButton::Middle, PointerButton::Back, PointerButton::Forward] {
        rt.button_down(x, y, button);
        rt.pointer_move(x + 20.0, y);
        rt.button_up(x + 20.0, y, button);
        rt.button_down(x, y, button);
        rt.button_up(x, y, button);
    }
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.plain_drags, rt.state.plain_presses), (0, 0));

    // Back and forward buttons press elements that opted in.
    for button in [PointerButton::Back, PointerButton::Forward] {
        rt.button_down(150.0, 150.0, button);
        rt.button_up(150.0, 150.0, button);
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.presses, [PointerButton::Middle, PointerButton::Primary, PointerButton::Back, PointerButton::Forward]);
}

#[test]
fn a_key_release_goes_to_the_focused_element_then_up_to_the_root() {
    let mut rt = app(S::default());
    let space = KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() };
    rt.state.space = true;
    assert!(rt.key_up(space.clone()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ups, [("shape", Key::Text(" ".into()), Mods::default()), ("root", Key::Text(" ".into()), Mods::default())], "with nothing focused, every handler hears it, the deepest first");
    assert!(!rt.state.space);

    let (x, y) = rt.find("shape").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.state.ups.clear();
    let shift = Mods { shift: true, ..Mods::default() };
    rt.key_up(KeyEvent { key: Key::Escape, mods: shift });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ups, [("shape", Key::Escape, shift), ("root", Key::Escape, shift)], "the focused element first, then its ancestors");

    // A key pressed while `shape` had focus still delivers its release to `shape` after a
    // canvas click blurs `shape`.
    rt.state.ups.clear();
    rt.key(space.clone());
    rt.pointer_down(150.0, 150.0);
    rt.pointer_up(150.0, 150.0);
    rt.key_up(space.clone());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ups, [("shape", Key::Text(" ".into()), Mods::default()), ("root", Key::Text(" ".into()), Mods::default())]);

    // IME composition (and the Enter or Escape release that ends it) never leaks to `on_key_up`.
    let (fx, fy) = rt.find("field").unwrap();
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(1.0 / 60.0);
    rt.state.ups.clear();
    rt.ime(Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()));
    rt.key_up(KeyEvent { key: Key::Text("i".into()), mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.ime(Ime::Commit("你".into()));
    rt.key_up(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.ups.is_empty(), "IME key releases must not leak: {:?}", rt.state.ups);
    assert_eq!(rt.state.edit.text, "你");
}

#[test]
fn without_key_up_handlers_a_release_needs_no_frame() {
    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| el().w(10.0).h(10.0), (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.key_up(KeyEvent { key: Key::Escape, mods: Mods::default() }));
    assert!(!rt.frame(1.0 / 60.0));
}

mod continuous_gesture_commits {
    use std::cell::Cell;
    use std::rc::Rc;

    use rune::{
        App, AppSpec, Cx, El, Env, GesturePhase, Key, KeyEvent, MagnifyEvent, Mods, RotateEvent,
        Runtime, Spring, Tx, WheelEvent, col, el,
    };

    const DT: f64 = 1.0 / 60.0;

    #[derive(Clone, Copy, Default)]
    enum MotionAsk {
        #[default]
        Default,
        Animated,
        AnimatedThenInstant,
        Instant,
        Settle,
        AnimatedAndRequestPoll,
    }

    struct State {
        shift: f32,
        take: bool,
        ask: MotionAsk,
        gesture_calls: usize,
        key_calls: usize,
    }

    impl Default for State {
        fn default() -> Self {
            Self {
                shift: 0.0,
                take: true,
                ask: MotionAsk::Default,
                gesture_calls: 0,
                key_calls: 0,
            }
        }
    }

    fn apply(s: &mut State, tx: &mut Tx) -> bool {
        s.gesture_calls += 1;
        match s.ask {
            MotionAsk::Default => {}
            MotionAsk::Animated => tx.animated(),
            MotionAsk::AnimatedThenInstant => {
                tx.animated();
                tx.instant();
            }
            MotionAsk::Instant => tx.instant(),
            MotionAsk::Settle => tx.settle(),
            MotionAsk::AnimatedAndRequestPoll => {
                tx.animated();
                tx.request_poll();
            }
        }
        if !s.take {
            return false;
        }
        s.shift += 100.0;
        true
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let surface = el()
            .key("surface")
            .size(600.0, 200.0)
            .on_wheel(|s: &mut State, _, tx| apply(s, tx))
            .on_magnify(|s: &mut State, _, tx| apply(s, tx))
            .on_rotate(|s: &mut State, _, tx| apply(s, tx));
        let pane = el()
            .key("pane")
            .h(40.0)
            .w(100.0 + s.shift)
            .motion(Spring::new(0.3, 0.0));
        col().size(600.0, 300.0).child(surface).child(pane)
    }

    fn runtime(state: State) -> Runtime<State> {
        let mut rt = Runtime::new(state, view, (600.0, 300.0), Env::new(true, 1.0));
        rt.on_key = Some(|s, _, _| {
            s.key_calls += 1;
            s.shift += 100.0;
            true
        });
        rt.frame(0.0);
        rt
    }

    fn pane_w<T>(rt: &Runtime<T>) -> f32 {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("pane"))
            .unwrap()
            .rect[2]
    }

    #[test]
    fn continuous_wheel_magnify_and_rotate_moved_snap_layout_by_default() {
        // 1. Trackpad precise wheel Moved snaps immediately with zero spring lag.
        let mut rt = runtime(State::default());
        rt.wheel_event(
            WheelEvent::new(0.0, -40.0)
                .at(100.0, 100.0)
                .phase(GesturePhase::Moved)
                .precise(true),
        );
        rt.frame(DT);
        assert_eq!(pane_w(&rt), 200.0, "precise on_wheel Moved must snap layout");

        // 2. Two-finger touch pan Moved snaps immediately.
        let mut rt = runtime(State::default());
        rt.wheel_event(
            WheelEvent::new(40.0, 0.0)
                .at(100.0, 100.0)
                .phase(GesturePhase::Moved)
                .touch(true),
        );
        rt.frame(DT);
        assert_eq!(pane_w(&rt), 200.0, "touch on_wheel Moved must snap layout");

        // 3. Trackpad/touch pinch Moved (`wheel == false`) snaps immediately.
        let mut rt = runtime(State::default());
        rt.magnify_event(
            MagnifyEvent::new(0.5)
                .at(100.0, 100.0)
                .phase(GesturePhase::Moved),
        );
        rt.frame(DT);
        assert_eq!(pane_w(&rt), 200.0, "on_magnify Moved must snap layout");

        // 4. Two-finger rotate Moved snaps immediately.
        let mut rt = runtime(State::default());
        rt.rotate_event(
            RotateEvent::new(30.0)
                .at(100.0, 100.0)
                .phase(GesturePhase::Moved),
        );
        rt.frame(DT);
        assert_eq!(pane_w(&rt), 200.0, "on_rotate Moved must snap layout");

        // 5. State-free `on_wheel_any` and `on_magnify_any` follow the same snap default.
        struct AnyState {
            shift: Rc<Cell<f32>>,
        }
        fn any_view(s: &AnyState, _: &mut Cx<AnyState>) -> El {
            let sw = s.shift.clone();
            let sm = s.shift.clone();
            let surface = el()
                .key("surface")
                .size(600.0, 200.0)
                .on_wheel_any(move |_, _| {
                    sw.set(sw.get() + 100.0);
                    true
                })
                .on_magnify_any(move |_, _| {
                    sm.set(sm.get() + 100.0);
                    true
                });
            let pane = el()
                .key("pane")
                .h(40.0)
                .w(100.0 + s.shift.get())
                .motion(Spring::new(0.3, 0.0));
            col().size(600.0, 300.0).child(surface).child(pane)
        }
        let mut any_rt = Runtime::new(
            AnyState { shift: Rc::new(Cell::new(0.0)) },
            any_view,
            (600.0, 300.0),
            Env::new(true, 1.0),
        );
        any_rt.frame(0.0);
        any_rt.wheel_event(
            WheelEvent::new(0.0, -40.0)
                .at(100.0, 100.0)
                .phase(GesturePhase::Moved)
                .precise(true),
        );
        any_rt.frame(DT);
        assert_eq!(pane_w(&any_rt), 200.0, "on_wheel_any precise Moved must snap");
        any_rt.magnify_event(
            MagnifyEvent::new(0.5)
                .at(100.0, 100.0)
                .phase(GesturePhase::Moved),
        );
        any_rt.frame(DT);
        assert_eq!(pane_w(&any_rt), 300.0, "on_magnify_any pinch Moved must snap");
    }

    #[test]
    fn explicit_tx_animated_overrides_continuous_gesture_snap() {
        let cases: [(&str, fn(&mut Runtime<State>)); 4] = [
            ("precise on_wheel", |rt| {
                rt.wheel_event(
                    WheelEvent::new(0.0, -40.0)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved)
                        .precise(true),
                );
            }),
            ("touch on_wheel", |rt| {
                rt.wheel_event(
                    WheelEvent::new(40.0, 0.0)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved)
                        .touch(true),
                );
            }),
            ("on_magnify", |rt| {
                rt.magnify_event(
                    MagnifyEvent::new(0.5)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved),
                );
            }),
            ("on_rotate", |rt| {
                rt.rotate_event(
                    RotateEvent::new(30.0)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved),
                );
            }),
        ];

        for (label, send) in cases {
            let mut rt = runtime(State { ask: MotionAsk::Animated, ..State::default() });
            send(&mut rt);
            rt.frame(DT);
            let w = pane_w(&rt);
            assert!(
                w > 100.0 && w < 200.0,
                "{label} with tx.animated() must spring instead of snapping: {w}"
            );
            rt.frame(1.0);
            assert_eq!(pane_w(&rt), 200.0, "{label} settles at target");

            // Last call wins: `tx.animated()` followed by `tx.instant()` still snaps.
            let mut rt = runtime(State { ask: MotionAsk::AnimatedThenInstant, ..State::default() });
            send(&mut rt);
            rt.frame(DT);
            assert_eq!(
                pane_w(&rt),
                200.0,
                "{label} with tx.animated() then tx.instant() must snap"
            );
        }
    }

    #[test]
    fn discrete_notches_ctrl_wheel_magnify_and_began_ended_animate_by_default() {
        // 1. Discrete notched mouse wheel animates by default.
        let mut rt = runtime(State::default());
        rt.wheel_event(WheelEvent::new(0.0, -120.0).at(100.0, 100.0).notch(true));
        rt.frame(DT);
        let w = pane_w(&rt);
        assert!(w > 100.0 && w < 200.0, "notched wheel must animate by default: {w}");

        // 2. Non-precise, non-touch wheel animates by default.
        let mut rt = runtime(State::default());
        rt.wheel_event(WheelEvent::new(0.0, -40.0).at(100.0, 100.0));
        rt.frame(DT);
        let w = pane_w(&rt);
        assert!(w > 100.0 && w < 200.0, "non-precise wheel must animate by default: {w}");

        // 3. Ctrl + wheel magnify (`wheel: true`) animates by default.
        let mut rt = runtime(State::default());
        rt.magnify_event(MagnifyEvent::new(0.2).at(100.0, 100.0).wheel(true));
        rt.frame(DT);
        let w = pane_w(&rt);
        assert!(w > 100.0 && w < 200.0, "MagnifyEvent {{ wheel: true }} must animate by default: {w}");

        // 4. `Began` and `Ended` phases animate by default across wheel, touch-wheel, magnify, rotate.
        let phased: [(&str, fn(&mut Runtime<State>, GesturePhase)); 4] = [
            ("precise on_wheel", |rt, phase| {
                let dy = if phase == GesturePhase::Ended { 0.0 } else { -40.0 };
                rt.wheel_event(WheelEvent::new(0.0, dy).at(100.0, 100.0).phase(phase).precise(true));
            }),
            ("touch on_wheel", |rt, phase| {
                let dx = if phase == GesturePhase::Ended { 0.0 } else { 40.0 };
                rt.wheel_event(WheelEvent::new(dx, 0.0).at(100.0, 100.0).phase(phase).touch(true));
            }),
            ("on_magnify", |rt, phase| {
                let d = if phase == GesturePhase::Ended { 0.0 } else { 0.25 };
                rt.magnify_event(MagnifyEvent::new(d).at(100.0, 100.0).phase(phase));
            }),
            ("on_rotate", |rt, phase| {
                let deg = if phase == GesturePhase::Ended { 0.0 } else { 15.0 };
                rt.rotate_event(RotateEvent::new(deg).at(100.0, 100.0).phase(phase));
            }),
        ];

        for (label, send) in phased {
            let mut rt = runtime(State::default());
            send(&mut rt, GesturePhase::Began);
            rt.frame(DT);
            let w_began = pane_w(&rt);
            assert!(
                w_began > 100.0 && w_began < 200.0,
                "{label} Began must animate by default: {w_began}"
            );
            rt.frame(1.0);
            assert_eq!(pane_w(&rt), 200.0);

            send(&mut rt, GesturePhase::Moved);
            rt.frame(DT);
            assert_eq!(pane_w(&rt), 300.0, "{label} Moved must snap by default");

            send(&mut rt, GesturePhase::Ended);
            rt.frame(DT);
            let w_ended = pane_w(&rt);
            assert!(
                w_ended > 300.0 && w_ended < 400.0,
                "{label} Ended must animate by default: {w_ended}"
            );
        }
    }

    #[test]
    fn unconsumed_continuous_gesture_leaves_commit_motion_untouched() {
        let cases: [(&str, fn(&mut Runtime<State>)); 4] = [
            ("precise on_wheel", |rt| {
                rt.wheel_event(
                    WheelEvent::new(0.0, -40.0)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved)
                        .precise(true),
                );
            }),
            ("touch on_wheel", |rt| {
                rt.wheel_event(
                    WheelEvent::new(40.0, 0.0)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved)
                        .touch(true),
                );
            }),
            ("on_magnify", |rt| {
                rt.magnify_event(
                    MagnifyEvent::new(0.5)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved),
                );
            }),
            ("on_rotate", |rt| {
                rt.rotate_event(
                    RotateEvent::new(30.0)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved),
                );
            }),
        ];

        for (label, send) in cases {
            let mut rt = runtime(State { take: false, ..State::default() });
            send(&mut rt);
            rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
            rt.frame(DT);
            assert_eq!(rt.state.gesture_calls, 1, "{label} handler ran and declined");
            assert_eq!(rt.state.key_calls, 1, "sibling key handler ran");
            let w = pane_w(&rt);
            assert!(
                w > 100.0 && w < 200.0,
                "declined {label} must not mutate tx.commit to snap sibling commit: {w}"
            );
        }

        // A declined inner handler calling `tx.animated()` must not prevent an outer consuming
        // continuous wheel handler from snapping by default.
        #[derive(Default)]
        struct Bubble {
            shift: f32,
            inner: bool,
            outer: bool,
        }
        fn bubble_view(s: &Bubble, _: &mut Cx<Bubble>) -> El {
            let inner = el()
                .key("inner")
                .size(600.0, 200.0)
                .on_wheel(|s: &mut Bubble, _, tx| {
                    s.inner = true;
                    tx.animated();
                    false
                });
            let pane = el()
                .key("pane")
                .h(40.0)
                .w(100.0 + s.shift)
                .motion(Spring::new(0.3, 0.0));
            col()
                .key("outer")
                .size(600.0, 300.0)
                .on_wheel(|s: &mut Bubble, _, _| {
                    s.outer = true;
                    s.shift += 100.0;
                    true
                })
                .child(inner)
                .child(pane)
        }
        let mut rt = Runtime::new(Bubble::default(), bubble_view, (600.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.wheel_event(
            WheelEvent::new(0.0, -40.0)
                .at(100.0, 100.0)
                .phase(GesturePhase::Moved)
                .precise(true),
        );
        rt.frame(DT);
        assert!(rt.state.inner && rt.state.outer);
        assert_eq!(
            pane_w(&rt),
            200.0,
            "outer consuming precise on_wheel must still snap after inner declined"
        );
    }

    #[test]
    fn declined_gesture_calling_instant_settle_or_animated_does_not_leak_commit_motion() {
        let cases: [(&str, fn(&mut Runtime<State>)); 4] = [
            ("precise on_wheel", |rt| {
                rt.wheel_event(
                    WheelEvent::new(0.0, -40.0)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved)
                        .precise(true),
                );
            }),
            ("touch on_wheel", |rt| {
                rt.wheel_event(
                    WheelEvent::new(40.0, 0.0)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved)
                        .touch(true),
                );
            }),
            ("on_magnify", |rt| {
                rt.magnify_event(
                    MagnifyEvent::new(0.5)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved),
                );
            }),
            ("on_rotate", |rt| {
                rt.rotate_event(
                    RotateEvent::new(30.0)
                        .at(100.0, 100.0)
                        .phase(GesturePhase::Moved),
                );
            }),
        ];

        // 1. Declining after `tx.instant()` or `tx.settle()` must not snap a sibling animated
        //    commit or land an already-running spring.
        for (label, send) in cases {
            let mut rt = runtime(State {
                take: false,
                ask: MotionAsk::Instant,
                ..State::default()
            });
            send(&mut rt);
            rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
            rt.frame(DT);
            assert_eq!(rt.state.gesture_calls, 1, "{label} declined after tx.instant()");
            assert_eq!(rt.state.key_calls, 1);
            let w = pane_w(&rt);
            assert!(
                w > 100.0 && w < 200.0,
                "declined {label} calling tx.instant() must not snap sibling commit: {w}"
            );

            let mut rt = runtime(State {
                take: false,
                ask: MotionAsk::Settle,
                ..State::default()
            });
            rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
            rt.frame(DT);
            let w0 = pane_w(&rt);
            assert!(w0 > 100.0 && w0 < 200.0, "initial spring running: {w0}");
            send(&mut rt);
            rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
            rt.frame(DT);
            assert_eq!(rt.state.gesture_calls, 1, "{label} declined after tx.settle()");
            assert_eq!(rt.state.key_calls, 2);
            let w1 = pane_w(&rt);
            assert!(
                w1 > w0 && w1 < 300.0,
                "declined {label} calling tx.settle() must not land running spring or snap sibling commit: {w0} -> {w1}"
            );

            // 2. Declining after `tx.animated()` must restore `tx.asked_motion` so a same-frame
            //    unprompted poll commit under `App::headless_runtime` (`motion_needs_cause`)
            //    still snaps rather than animating.
            let mut app_rt = App::new(AppSpec::new(
                "DeclineAnimated",
                (600.0, 300.0),
                || State {
                    take: false,
                    ask: MotionAsk::AnimatedAndRequestPoll,
                    ..State::default()
                },
                view,
            ))
            .headless_runtime((600.0, 300.0), Env::new(true, 1.0));
            app_rt.poll = Some(|s, _, _| {
                if s.gesture_calls > 0 && s.shift == 0.0 {
                    s.shift += 100.0;
                    true
                } else {
                    false
                }
            });
            app_rt.frame(0.0);
            send(&mut app_rt);
            app_rt.frame(DT);
            assert_eq!(app_rt.state.gesture_calls, 1, "{label} declined after tx.animated()");
            assert_eq!(
                pane_w(&app_rt),
                200.0,
                "declined {label} calling tx.animated() must not leak asked_motion into unprompted poll commit"
            );
        }
    }
}
