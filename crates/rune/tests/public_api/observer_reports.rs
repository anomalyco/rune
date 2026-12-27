//! `El::on_layout`, `El::on_drawn_layout` and `El::on_visible` as an element comes, changes,
//! leaves at once, comes back and fades out.
use rune::{Env, Runtime, Transition, col, el};

#[derive(Default)]
struct S {
    top: f32,
    show: bool,
    fade: bool,
    log: Vec<String>,
}

fn view(s: &S, _: &mut rune::Cx<S>) -> rune::El {
    let mut root = col().w_full().h_full().child(el().key("top").w_full().h(s.top));
    if s.show {
        let mut card = el().key("card").w(100.0).h(40.0)
            .on_layout(|s: &mut S, r| s.log.push(format!("layout {r:?}")))
            .on_drawn_layout(|s: &mut S, r| s.log.push(format!("drawn {r:?}")))
            .on_visible(|s: &mut S, on, _| s.log.push(format!("visible {on}")));
        if s.fade { card = card.transition(Transition::opacity()); }
        root = root.child(card);
    }
    root
}

fn settle(rt: &mut Runtime<S>) -> String {
    for _ in 0..30 { rt.frame(0.1); }
    std::mem::take(&mut rt.state.log).join("; ")
}

#[test]
fn reports_follow_an_element_in_through_changes_and_out() {
    let mut rt = Runtime::new(S { show: true, ..S::default() }, view, (300.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let mut steps = vec![settle(&mut rt)];
    rt.update(|s, _| s.top = 100.0);
    steps.push(settle(&mut rt));
    rt.update(|s, _| s.top = 300.0);
    steps.push(settle(&mut rt));
    rt.update(|s, _| s.show = false);
    steps.push(settle(&mut rt));
    rt.update(|s, _| { s.show = true; s.top = 0.0; });
    steps.push(settle(&mut rt));
    rt.update(|s, _| s.fade = true);
    steps.push(settle(&mut rt));
    rt.update(|s, _| s.show = false);
    steps.push(settle(&mut rt));
    rt.update(|s, _| s.show = true);
    steps.push(settle(&mut rt));
    assert_eq!(steps, [
        "layout [0.0, 0.0, 100.0, 40.0]; drawn [0.0, 0.0, 100.0, 40.0]; visible true",
        "layout [0.0, 100.0, 100.0, 40.0]; drawn [0.0, 100.0, 100.0, 40.0]",
        "layout [0.0, 300.0, 100.0, 40.0]; visible false; drawn [0.0, 300.0, 100.0, 40.0]",
        // Removed at once: nothing more, and nothing kept.
        "",
        // Back where it started: heard again as new.
        "layout [0.0, 0.0, 100.0, 40.0]; visible true; drawn [0.0, 0.0, 100.0, 40.0]",
        // A transition changes no rect.
        "",
        // Fading out while visible: reports leaving visibility, with no layout or drawn updates.
        "visible false",
        "layout [0.0, 0.0, 100.0, 40.0]; visible true; drawn [0.0, 0.0, 100.0, 40.0]",
    ]);
}

#[test]
fn headless_timer_split_delivers_layout_reports_in_order() {
    use rune::{Cx, El, Tx};
    use std::time::Duration;

    #[derive(Default)]
    struct State {
        layout: Vec<f32>,
        screen: Vec<f32>,
        drawn: Vec<f32>,
        deadline: Option<f64>,
    }

    fn row_view(_: &State, _: &mut Cx<State>) -> El {
        el().key("row")
            .w_full()
            .h(40.0)
            .on_layout(|s: &mut State, r| s.layout.push(r[2]))
            .on_screen_layout(|s: &mut State, r| s.screen.push(r[2]))
            .on_drawn_layout(|s: &mut State, r| s.drawn.push(r[2]))
    }

    fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
        let deadline = match s.deadline {
            Some(d) if d > now => d,
            _ => now + 0.055,
        };
        s.deadline = Some(deadline);
        tx.wake_after(Duration::from_secs_f64(deadline - now));
        false
    }

    let dt = 0.01675; // slightly longer than 1/60 s so a due timer splits the step
    let mut rt = Runtime::new(State::default(), row_view, (1600.0, 100.0), Env::new(true, 1.0));
    rt.poll = Some(poll);
    rt.frame(0.0);
    rt.frame(dt);
    for width in [1590.0, 1580.0, 1570.0] {
        rt.set_viewport((width, 100.0), 1.0);
        rt.frame(dt);
    }
    for _ in 0..120 {
        rt.frame(dt);
    }
    let laid_out = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("row"))
        .unwrap()
        .rect[2];
    assert_eq!(laid_out, 1570.0);
    assert_eq!(rt.state.layout, [1600.0, 1590.0, 1580.0, 1570.0]);
    assert_eq!(rt.state.screen, [1600.0, 1590.0, 1580.0, 1570.0]);
    assert_eq!(rt.state.drawn.last().copied(), Some(laid_out), "drawn: {:?}", rt.state.drawn);
    assert!(
        rt.state.drawn.windows(2).all(|w| w[0] >= w[1]),
        "drawn widths must never report an older width after a newer one: {:?}",
        rt.state.drawn,
    );
}

#[test]
fn headless_timer_split_preserves_visibility_layout_order_and_delays_input() {
    use rune::{Cx, El, Tx};
    use std::time::Duration;

    #[derive(Default)]
    struct State {
        width: f32,
        top: f32,
        layout: Vec<f32>,
        visible: Vec<bool>,
        press_clock: Option<f64>,
        deadline: Option<f64>,
    }

    fn card_view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .instant_changes()
            .child(
                el().key("btn")
                    .w(40.0)
                    .h(40.0)
                    .on_press(|s: &mut State, tx: &mut Tx| s.press_clock = Some(tx.clock())),
            )
            .child(el().key("spacer").w_full().h(s.top))
            .child(
                el().key("card")
                    .w(s.width)
                    .h(40.0)
                    .on_layout(|s: &mut State, r| s.layout.push(r[2]))
                    .on_visible(|s: &mut State, on, _| s.visible.push(on)),
            )
    }

    fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
        let deadline = match s.deadline {
            Some(d) if d > now => d,
            _ => now + 0.055,
        };
        s.deadline = Some(deadline);
        tx.wake_after(Duration::from_secs_f64(deadline - now));
        false
    }

    let dt = 0.01675;
    let mut rt = Runtime::new(
        State { width: 200.0, top: 0.0, ..State::default() },
        card_view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(poll);
    rt.frame(0.0);
    rt.frame(dt);

    // Frame at t = 2*dt: push card off-screen and resize to 180 -> queues Layout(180) and Visible(false).
    rt.update(|s, _| {
        s.width = 180.0;
        s.top = 300.0;
    });
    rt.frame(dt);

    // Frame at t = 3*dt: bring card back on-screen at width 160 -> queues Layout(160) and Visible(true).
    rt.update(|s, _| {
        s.width = 160.0;
        s.top = 0.0;
    });
    rt.frame(dt);

    // Frame at t = 4*dt (crosses the 0.055s timer): push off-screen at width 140 AND queue a press.
    rt.update(|s, _| {
        s.width = 140.0;
        s.top = 300.0;
    });
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(dt);
    let target_clock = rt.clock;

    for _ in 0..10 {
        rt.frame(dt);
    }

    assert_eq!(rt.state.layout, [200.0, 180.0, 160.0, 140.0]);
    assert_eq!(rt.state.visible, [true, false, true, false]);
    let press_clock = rt.state.press_clock.expect("queued press ran");
    assert!(
        (press_clock - target_clock).abs() < 1e-9,
        "queued press must still run at target clock {target_clock}, got {press_clock}",
    );
}

#[test]
fn headless_coarse_step_with_multiple_timers_keeps_layout_reports_monotonic() {
    use rune::{Cx, El, Tx};
    use std::time::Duration;

    struct State {
        width: f32,
        reports: Vec<f32>,
    }

    fn box_view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().instant_changes().child(
            el().key("box")
                .w(s.width)
                .h(40.0)
                .on_layout(|s: &mut State, r| s.reports.push(r[2])),
        )
    }

    fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
        if now == 0.0 {
            tx.wake_after(Duration::from_millis(50));
            tx.wake_after(Duration::from_millis(100));
            return false;
        }
        if (now - 0.05).abs() < 1e-6 {
            s.width = 240.0;
            return true;
        }
        if (now - 0.10).abs() < 1e-6 {
            s.width = 180.0;
            return true;
        }
        false
    }

    let mut rt = Runtime::new(
        State { width: 300.0, reports: Vec::new() },
        box_view,
        (400.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(poll);
    rt.frame(0.0); // commits 300.0 -> queues Layout(300.0), arms 50 ms and 100 ms timers

    // Single coarse step crossing both timers while Layout(300.0) is still queued.
    rt.frame(0.15);
    rt.frame(1.0 / 60.0);

    let laid_out = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("box"))
        .unwrap()
        .rect[2];
    assert_eq!(laid_out, 180.0);
    assert_eq!(rt.state.reports, [300.0, 240.0, 180.0]);
}

#[test]
fn on_layout_any_exact_reports_sub_half_point_width_changes_with_fixed_height() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use rune::{Cx, El};

    struct State {
        width: f32,
        coarse: Rc<RefCell<Vec<[f32; 4]>>>,
        exact: Rc<RefCell<Vec<[f32; 4]>>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let coarse = Rc::clone(&s.coarse);
        let exact = Rc::clone(&s.exact);
        col()
            .w_full()
            .h_full()
            .instant_changes()
            .child(el().key("coarse").size(s.width, 80.0).on_layout_any(move |r, tx| {
                coarse.borrow_mut().push(r);
                tx.live_only();
            }))
            .child(el().key("exact").size(s.width, 80.0).on_layout_any_exact(move |r, tx| {
                exact.borrow_mut().push(r);
                tx.live_only();
            }))
    }

    let coarse = Rc::new(RefCell::new(Vec::new()));
    let exact = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        State { width: 100.0, coarse: Rc::clone(&coarse), exact: Rc::clone(&exact) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(coarse.borrow().len(), 1);
    assert_eq!(exact.borrow().len(), 1);
    assert_eq!(exact.borrow()[0], [0.0, 80.0, 100.0, 80.0]);

    // Sub-half-point width resize with fixed height and position:
    // on_layout_any keeps its half-point deadband, while on_layout_any_exact fires immediately.
    rt.update(|s, _| s.width = 100.25);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(coarse.borrow().len(), 1, "on_layout_any preserves >0.5 pt threshold");
    assert_eq!(exact.borrow().len(), 2, "on_layout_any_exact reports <=0.5 pt width change");
    assert_eq!(exact.borrow()[1], [0.0, 80.0, 100.25, 80.0]);

    // Idle frames after exact report settle cleanly with zero extra reports or commits.
    let commits = rt.stats.commits;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(exact.borrow().len(), 2);
    assert_eq!(rt.stats.commits, commits);

    // Resizing back by 0.25 pt also fires once and settles.
    rt.update(|s, _| s.width = 100.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(coarse.borrow().len(), 1);
    assert_eq!(exact.borrow().len(), 3);
    assert_eq!(exact.borrow()[2], [0.0, 80.0, 100.0, 80.0]);
}
