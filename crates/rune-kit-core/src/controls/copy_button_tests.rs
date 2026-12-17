use std::cell::Cell;

use rune::{Color, CopyError, Cx, El, Env, Runtime, Tx, col};
use rune::machine::Attempt;

use super::*;

#[test]
fn state_machine_transitions_rearms_and_ignores_stale_attempts() {
    let mut st = CopyButtonState::new();
    assert_eq!(st.phase(), CopyButtonPhase::Idle);
    assert!(!st.is_copied());
    assert_eq!(st.due(), None);

    // Non-positive and non-finite durations keep Idle without emitting wakes.
    for (now, dur) in [
        (0.0, 0.0),
        (1.0, -2.0),
        (1.0, f64::NAN),
        (1.0, f64::INFINITY),
        (f64::NAN, 2.0),
        (f64::INFINITY, 2.0),
    ] {
        let fx: Vec<_> = st.trigger(now, dur).into_iter().collect();
        assert!(fx.is_empty(), "expected no wake for now={now}, dur={dur}");
        assert!(!st.is_copied());
    }

    // Trigger at t=1.0 for 2.0s -> due at t=3.0.
    let fx1: Vec<_> = st.trigger(1.0, 2.0).into_iter().collect();
    assert_eq!(fx1.len(), 1);
    let CopyButtonEffect::WakeAt { attempt: a1, due: d1 } = fx1[0];
    assert_eq!(d1, 3.0);
    assert!(st.is_copied());
    assert_eq!(st.due(), Some((a1, 3.0)));

    // Before due (and non-finite clock): stays Copied.
    assert!(!st.poll(f64::NAN));
    assert!(!st.poll(2.999));
    assert!(st.is_copied());

    // Re-trigger at t=2.5 for 2.0s -> new attempt, due extends to t=4.5.
    let fx2: Vec<_> = st.trigger(2.5, 2.0).into_iter().collect();
    let CopyButtonEffect::WakeAt { attempt: a2, due: d2 } = fx2[0];
    assert_ne!(a1, a2);
    assert_eq!(d2, 4.5);

    // Stale timeout for attempt 1 (or fabricated attempt) is ignored.
    let stale_fx: Vec<_> = st.step(CopyButtonEvent::Timeout { attempt: a1 }).into_iter().collect();
    assert!(stale_fx.is_empty());
    let bogus_fx: Vec<_> = st.step(CopyButtonEvent::Timeout { attempt: Attempt(999) }).into_iter().collect();
    assert!(bogus_fx.is_empty());
    assert!(st.is_copied());

    // Old due time t=3.0 does not clear the extended window.
    assert!(!st.poll(3.0));
    assert!(st.is_copied());

    // Reaching t=4.5 reverts to Idle and reports change once.
    assert!(st.poll(4.5));
    assert!(!st.is_copied());
    assert_eq!(st.due(), None);
    assert!(!st.poll(5.0));

    // Timeout with matching attempt clears immediately.
    let fx3: Vec<_> = st.trigger(10.0, 1.5).into_iter().collect();
    let CopyButtonEffect::WakeAt { attempt: a3, .. } = fx3[0];
    let done_fx: Vec<_> = st.step(CopyButtonEvent::Timeout { attempt: a3 }).into_iter().collect();
    assert!(done_fx.is_empty());
    assert!(!st.is_copied());

    // Manual reset reports whether state changed.
    assert!(!st.reset());
    let _fx4: Vec<_> = st.trigger(12.0, 1.0).into_iter().collect();
    assert!(st.is_copied());
    assert!(st.reset());
    assert!(!st.is_copied());
}

#[test]
fn runtime_icon_copy_button_copies_shows_copied_and_reverts_on_clock() {
    #[derive(Default)]
    struct App {
        copy: CopyButtonState,
        callbacks: usize,
        clicked_at: Option<f64>,
        scale: f32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true).with_text_scale(s.scale);
        col().child(
            CopyButton::new("rune-4300-payload")
                .duration(1.5)
                .bind(&s.copy, |a: &mut App| &mut a.copy)
                .on_copy(|a: &mut App, tx| {
                    a.callbacks += 1;
                    a.clicked_at = Some(tx.clock());
                })
                .build(&k)
                .key("copy-icon"),
        )
    }

    fn poll(s: &mut App, now: f64, _: &mut Tx) -> bool {
        s.copy.poll(now)
    }

    let k = Kit::neutral(true);
    let board = rune::clipboard::memory();
    let mut rt = Runtime::new(
        App { copy: CopyButtonState::new(), callbacks: 0, clicked_at: None, scale: 1.0 },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(poll);
    rt.use_clipboard(&board);
    rt.frame(0.0);

    let find_el = |rt: &Runtime<App>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"))
    };

    // Resting state: label is "Copy", square Regular IconButton (24x24), clipboard empty.
    let btn = find_el(&rt, "copy-icon");
    assert_eq!(btn.label.as_deref(), Some("Copy"));
    assert_eq!(btn.rect[2], 24.0);
    assert_eq!(btn.rect[3], 24.0);
    assert_eq!(board.text(), None);

    // Click at t=0.0 -> copies text, enters Copied state, tints check icon with success.icon, arms wake.
    rt.click("copy-icon");
    rt.frame(0.0);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("rune-4300-payload"));
    assert_eq!(rt.state.callbacks, 1);
    assert!(rt.state.copy.is_copied());
    assert_eq!(find_el(&rt, "copy-icon").label.as_deref(), Some("Copied"));
    let clicked_at = rt.state.clicked_at.expect("click clock recorded");
    let due = rt.state.copy.due().expect("wake due").1;
    assert!((due - (clicked_at + 1.5)).abs() < 1e-6, "clicked_at={clicked_at}, due={due}");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.wake_deadline().is_some_and(|w| (w - due).abs() < 1e-6),
        "expected wake_deadline={due}, got {:?}",
        rt.wake_deadline(),
    );
    let icon_el = find_el(&rt, "icon");
    assert_eq!(icon_el.text_color, Some(k.c.success.icon));

    // Advance 1.0s (< 1.5s) -> still Copied.
    rt.frame(1.0);
    assert!(rt.state.copy.is_copied());
    assert_eq!(find_el(&rt, "copy-icon").label.as_deref(), Some("Copied"));

    // Advance another 0.6s (total 1.6s >= 1.5s) -> reverts to Copy.
    rt.frame(0.6);
    assert!(!rt.state.copy.is_copied());
    assert_eq!(find_el(&rt, "copy-icon").label.as_deref(), Some("Copy"));

    // Follows Kit::with_text_scale cleanly.
    rt.update(|s, _| s.scale = 1.5);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let scaled_btn = find_el(&rt, "copy-icon");
    let expected_side = Kit::neutral(true).with_text_scale(1.5).icon_button_metrics(ControlSize::Regular).size;
    assert!(
        (scaled_btn.target[2] - expected_side).abs() < 0.5,
        "expected width {expected_side}, got {:?}",
        scaled_btn.target,
    );
    assert!(
        (scaled_btn.target[3] - expected_side).abs() < 0.5,
        "expected height {expected_side}, got {:?}",
        scaled_btn.target,
    );
}

#[test]
fn labeled_unbound_and_disabled_copy_buttons_behave_cleanly() {
    const CUSTOM_TINT: Color = Color { r: 0.1, g: 0.8, b: 0.4, a: 1.0 };

    struct App {
        copied: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .items_start()
            .child(
                CopyButton::new("direct-text")
                    .show_label(true)
                    .label("Copy token")
                    .copied_label("Token copied")
                    .copied_color(CUSTOM_TINT)
                    .copied(s.copied)
                    .build(&k)
                    .key("labeled"),
            )
            .child(
                CopyButton::new("must-not-copy")
                    .disabled(true)
                    .build(&k)
                    .key("disabled"),
            )
    }

    let board = rune::clipboard::memory();
    let mut rt = Runtime::new(App { copied: false }, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    rt.frame(0.0);

    let child_of = |rt: &Runtime<App>, parent: &str, child: &str| {
        let els = rt.elements();
        let p = els.iter().find(|e| e.key.as_deref() == Some(parent)).expect("parent");
        let path = format!("{}/{child}", p.path);
        els.into_iter().find(|e| e.path == path)
    };

    assert_eq!(child_of(&rt, "labeled", "label").and_then(|e| e.text).as_deref(), Some("Copy token"));

    // Disabled button drops its press handler and does not touch the clipboard.
    rt.click("disabled");
    rt.frame(0.0);
    assert_eq!(board.text(), None);

    // Unbound button still copies its payload to the clipboard.
    rt.click("labeled");
    rt.frame(0.0);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("direct-text"));

    // Controlled `.copied(true)` switches visible text and icon tint.
    rt.update(|s, _| s.copied = true);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(child_of(&rt, "labeled", "label").and_then(|e| e.text).as_deref(), Some("Token copied"));
    assert_eq!(child_of(&rt, "labeled", "icon").and_then(|e| e.text_color), Some(CUSTOM_TINT));
}

fn announcer_label<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    let tree = rt.accessibility_json();
    let kids = tree["children"].as_array()?;
    let status = kids.iter().find(|n| n["role"].as_str() == Some("status") && n.get("key").is_none())?;
    status
        .get("name")
        .and_then(rune::rune_json::Value::as_str)
        .map(|s| s.trim_end_matches('\u{200B}').to_owned())
}

#[test]
fn lazy_copy_button_defers_evaluation_and_handles_some_and_none() {
    struct App {
        copy: CopyButtonState,
        allow_copy: bool,
        evaluations: usize,
        callbacks: usize,
        payload: String,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .items_start()
            .child(
                CopyButton::lazy(|a: &mut App| {
                    a.evaluations += 1;
                    a.allow_copy.then(|| a.payload.clone())
                })
                .duration(1.5)
                .copied_label("Payload copied")
                .bind(&s.copy, |a: &mut App| &mut a.copy)
                .on_copy(|a: &mut App, _| a.callbacks += 1)
                .build(&k)
                .key("lazy-copy"),
            )
            .child(
                CopyButton::lazy(|a: &mut App| {
                    a.evaluations += 1;
                    Some("blocked".to_owned())
                })
                .disabled(true)
                .build(&k)
                .key("lazy-disabled"),
            )
    }

    fn poll(s: &mut App, now: f64, _: &mut Tx) -> bool {
        s.copy.poll(now)
    }

    let board = rune::clipboard::memory();
    let mut rt = Runtime::new(
        App {
            copy: CopyButtonState::new(),
            allow_copy: false,
            evaluations: 0,
            callbacks: 0,
            payload: "serialized-on-demand".to_owned(),
        },
        view,
        (240.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(poll);
    rt.use_clipboard(&board);
    rt.frame(0.0);
    rt.frame(0.1);

    let find_el = |rt: &Runtime<App>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"))
    };

    // Rendering never evaluates lazy providers.
    assert_eq!(rt.state.evaluations, 0);
    assert_eq!(board.text(), None);
    assert_eq!(announcer_label(&rt), None);

    // Disabled lazy button drops its handler and never evaluates.
    rt.click("lazy-disabled");
    rt.frame(0.0);
    assert_eq!(rt.state.evaluations, 0);
    assert_eq!(board.text(), None);

    // Returning None skips tx.copy, skips confirmation state, skips announcement, and skips on_copy.
    rt.click("lazy-copy");
    rt.frame(0.0);
    assert_eq!(rt.state.evaluations, 1);
    assert_eq!(board.text(), None);
    assert!(!rt.state.copy.is_copied());
    assert_eq!(rt.state.copy.due(), None);
    assert_eq!(rt.state.callbacks, 0);
    assert_eq!(announcer_label(&rt), None);
    assert_eq!(find_el(&rt, "lazy-copy").label.as_deref(), Some("Copy"));

    // Returning Some(text) copies on press, enters Copied state, announces, and invokes on_copy.
    rt.update(|s, _| s.allow_copy = true);
    rt.click("lazy-copy");
    rt.frame(0.0);
    assert_eq!(rt.state.evaluations, 2);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("serialized-on-demand"));
    assert!(rt.state.copy.is_copied());
    let due = rt.state.copy.due().expect("lazy copy arms confirmation timer");
    assert_eq!(rt.state.callbacks, 1);
    assert_eq!(find_el(&rt, "lazy-copy").label.as_deref(), Some("Payload copied"));
    assert_eq!(announcer_label(&rt).as_deref(), Some("Payload copied"));

    // Returning None while already copied does not re-arm the timer or invoke on_copy.
    rt.update(|s, _| s.allow_copy = false);
    rt.click("lazy-copy");
    rt.frame(0.0);
    assert_eq!(rt.state.evaluations, 3);
    assert_eq!(rt.state.callbacks, 1);
    assert_eq!(rt.state.copy.due(), Some(due));

    // Clock expiry reverts back to idle.
    rt.frame(1.6);
    assert!(!rt.state.copy.is_copied());
    assert_eq!(find_el(&rt, "lazy-copy").label.as_deref(), Some("Copy"));
}

#[test]
fn lazy_any_copy_button_copies_some_and_skips_none() {
    struct App {
        copy: CopyButtonState,
        ready: Rc<Cell<bool>>,
        calls: Rc<Cell<usize>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let ready = Rc::clone(&s.ready);
        let calls = Rc::clone(&s.calls);
        col().child(
            CopyButton::lazy_any(move || {
                calls.set(calls.get() + 1);
                ready.get().then(|| "from-lazy-any".to_owned())
            })
            .bind(&s.copy, |a: &mut App| &mut a.copy)
            .build(&k)
            .key("lazy-any"),
        )
    }

    let board = rune::clipboard::memory();
    let ready = Rc::new(Cell::new(false));
    let calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        App { copy: CopyButtonState::new(), ready: Rc::clone(&ready), calls: Rc::clone(&calls) },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);
    assert_eq!(calls.get(), 0);

    rt.click("lazy-any");
    rt.frame(0.0);
    assert_eq!(calls.get(), 1);
    assert_eq!(board.text(), None);
    assert!(!rt.state.copy.is_copied());
    assert_eq!(announcer_label(&rt), None);

    ready.set(true);
    rt.click("lazy-any");
    rt.frame(0.0);
    assert_eq!(calls.get(), 2);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("from-lazy-any"));
    assert!(rt.state.copy.is_copied());
    assert_eq!(announcer_label(&rt).as_deref(), Some("Copied"));
}

#[test]
fn deferred_and_on_press_tx_support_explicit_async_trigger_tx() {
    #[derive(Default)]
    struct App {
        copy: CopyButtonState,
        can_copy: bool,
        presses: usize,
        outcomes: Vec<Result<(), CopyError>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .items_start()
            .child(
                CopyButton::on_press_tx(|a: &mut App, tx| {
                    a.presses += 1;
                    if !a.can_copy {
                        return;
                    }
                    tx.copy_then("async-payload", |a: &mut App, res, tx| {
                        a.outcomes.push(res.clone());
                        if res.is_ok() {
                            a.copy.trigger_tx(1.5, tx);
                            tx.announce("Async copied", LiveRegion::Polite);
                        }
                    });
                })
                .copied_label("Async copied")
                .bind(&s.copy, |a: &mut App| &mut a.copy)
                .build(&k)
                .key("async-copy"),
            )
            .child(
                CopyButton::deferred()
                    .copied(s.copy.is_copied())
                    .on_copy_handler(TxHandler::new(|a: &mut App, _| a.presses += 10))
                    .build(&k)
                    .key("deferred-handler"),
            )
            .child(
                CopyButton::deferred()
                    .copied(s.copy.is_copied())
                    .build(&k)
                    .key("deferred-empty"),
            )
    }

    fn poll(s: &mut App, now: f64, _: &mut Tx) -> bool {
        s.copy.poll(now)
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 180.0), Env::new(true, 1.0));
    rt.poll = Some(poll);
    rt.frame(0.0);

    let find_el = |rt: &Runtime<App>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"))
    };

    // Guarded press skips clipboard write, confirmation, and announcement.
    rt.click("async-copy");
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1);
    assert!(rt.take_copy_request().is_none());
    assert!(!rt.state.copy.is_copied());
    assert_eq!(announcer_label(&rt), None);

    // Async write in flight stays idle until the host resolves it; rejection keeps it idle.
    rt.update(|s, _| s.can_copy = true);
    rt.click("async-copy");
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 2);
    let write = rt.take_copy_request().expect("pending async copy");
    assert_eq!(write.content().text(), "async-payload");
    let id = write.id().expect("copy_then completion id");
    assert!(!rt.state.copy.is_copied());
    assert_eq!(find_el(&rt, "async-copy").label.as_deref(), Some("Copy"));
    assert_eq!(announcer_label(&rt), None);

    assert!(rt.complete_copy(id, Err(CopyError::Failed("clipboard denied".into()))));
    rt.frame(0.0);
    assert_eq!(rt.state.outcomes, vec![Err(CopyError::Failed("clipboard denied".into()))]);
    assert!(!rt.state.copy.is_copied());
    assert_eq!(announcer_label(&rt), None);

    // Host Ok(()) triggers CopyButtonState::trigger_tx explicitly, updates UI, announces, and expires.
    rt.click("async-copy");
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 3);
    let write2 = rt.take_copy_request().expect("second pending async copy");
    let id2 = write2.id().expect("second completion id");
    assert!(!rt.state.copy.is_copied());

    assert!(rt.complete_copy(id2, Ok(())));
    rt.frame(0.0);
    assert_eq!(rt.state.outcomes.len(), 2);
    assert_eq!(rt.state.outcomes[1], Ok(()));
    assert!(rt.state.copy.is_copied());
    assert_eq!(find_el(&rt, "async-copy").label.as_deref(), Some("Async copied"));
    assert_eq!(announcer_label(&rt).as_deref(), Some("Async copied"));

    rt.frame(1.0);
    assert!(rt.state.copy.is_copied());
    rt.frame(0.6);
    assert!(!rt.state.copy.is_copied());
    assert_eq!(find_el(&rt, "async-copy").label.as_deref(), Some("Copy"));

    // Deferred with on_copy_handler and handler-less deferred button do not auto-copy or confirm.
    rt.click("deferred-handler");
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 13);
    assert!(rt.take_copy_request().is_none());
    assert!(!rt.state.copy.is_copied());

    rt.click("deferred-empty");
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 13);
    assert!(rt.take_copy_request().is_none());
}
