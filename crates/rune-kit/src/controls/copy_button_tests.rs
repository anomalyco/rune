use rune::{Color, Cx, El, Env, Runtime, Tx, col};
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
