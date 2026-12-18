//! Public-API tests for custom/headless clipboard paste-request draining and completion
//! (`Runtime::take_paste_requests`, `Runtime::complete_paste`, `Runtime::try_complete_paste`,
//! `Runtime::has_pending_paste`, `PasteRequest`, and `PasteCompletion`).

use std::time::Duration;

use rune::{
    ClipboardContent, Cx, El, Env, Ime, Key, KeyEvent, Mods, PasteCompletion, PasteRequest,
    Runtime, TextEdit, TextStyle, col, el, text_input,
};

#[derive(Default)]
struct State {
    first: TextEdit,
    second: TextEdit,
    submitted: Vec<String>,
    root_pasted: Vec<String>,
    root_html: Vec<Option<String>>,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    col()
        .size(300.0, 200.0)
        .on_paste_content(|s: &mut State, content, _| {
            s.root_pasted.push(content.text().to_owned());
            s.root_html.push(content.html().map(str::to_owned));
        })
        .child(
            text_input(&s.first, style)
                .single_line()
                .key("first")
                .size(200.0, 32.0)
                .on_edit(|s: &mut State| &mut s.first)
                .on_submit(|s: &mut State, _| s.submitted.push(s.first.text.clone())),
        )
        .child(
            text_input(&s.second, style)
                .single_line()
                .key("second")
                .size(200.0, 32.0)
                .on_edit(|s: &mut State| &mut s.second),
        )
}

fn primary_mods() -> Mods {
    Mods {
        cmd: true,
        ctrl: !cfg!(target_os = "macos"),
        logo: cfg!(target_os = "macos"),
        ..Mods::default()
    }
}

fn cmd_v() -> KeyEvent {
    KeyEvent {
        key: Key::Command('v'),
        mods: primary_mods(),
    }
}

fn text_key(ch: &str) -> KeyEvent {
    KeyEvent {
        key: Key::Text(ch.into()),
        mods: Mods::default(),
    }
}

fn enter_key() -> KeyEvent {
    KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    }
}

fn click(rt: &mut Runtime<State>, key: &str) {
    let (x, y) = rt.find(key).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
}

fn focused_first() -> Runtime<State> {
    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_system_caret_blink(None);
    rt.frame(0.0);
    click(&mut rt, "first");
    rt.frame(0.0);
    rt
}

#[test]
fn ctrl_v_and_tx_request_paste_drain_once_in_fifo_order() {
    let mut rt = focused_first();
    assert!(!rt.has_pending_paste());
    assert!(rt.take_paste_requests().is_empty());

    // Ctrl/Cmd+V enqueues a focused PasteRequest drained exactly once.
    rt.key(cmd_v());
    rt.frame(0.0);
    let reqs: Vec<PasteRequest> = rt.take_paste_requests();
    assert_eq!(reqs.len(), 1);
    let first_req: rune::runtime::PasteRequest = reqs[0].clone();
    assert!(first_req.id > 0);
    assert!(first_req.target.is_some());
    assert!(rt.take_paste_requests().is_empty(), "second drain must be empty");

    // Tx::request_paste latches immediately during update (even before the next frame).
    rt.update(|_, tx| {
        tx.request_paste();
        tx.request_paste();
    });
    let tx_reqs = rt.take_paste_requests();
    assert_eq!(tx_reqs.len(), 2);
    assert!(tx_reqs[0].id > first_req.id);
    assert!(tx_reqs[1].id > tx_reqs[0].id);
    assert_eq!(tx_reqs[0].target, first_req.target);
    assert_eq!(tx_reqs[1].target, first_req.target);
    assert!(rt.take_paste_requests().is_empty());
}

#[test]
fn complete_paste_delivers_text_and_flushes_buffered_keys_immediately() {
    let mut rt = focused_first();
    assert_eq!(rt.next_wake(), None);

    // Same-frame Ctrl/Cmd+V followed immediately by typed characters and Enter.
    rt.key(cmd_v());
    rt.key(text_key("a"));
    rt.key(text_key("b"));
    rt.key(text_key("c"));
    rt.key(enter_key());
    rt.frame(0.0);

    assert_eq!(rt.state.first.text, "");
    assert!(rt.state.submitted.is_empty());
    assert!(rt.has_pending_paste());
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));

    let reqs = rt.take_paste_requests();
    assert_eq!(reqs.len(), 1);
    assert!(rt.take_paste_requests().is_empty());

    // Completing the paste releases the barrier and flushes buffered keys on dt = 0.0 (no 500ms wait).
    assert!(rt.complete_paste(reqs[0].id, Some(ClipboardContent::new("PASTE-"))));
    assert!(!rt.has_pending_paste());
    assert_eq!(rt.next_wake(), None);
    assert!(rt.has_pending_input());

    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "PASTE-abc");
    assert_eq!(rt.state.submitted, ["PASTE-abc"]);

    // Cross-frame buffered IME + keystrokes also flush in strict FIFO order on completion.
    rt.state.first.clear();
    rt.frame(0.0);
    rt.key(cmd_v());
    rt.frame(0.0);
    let reqs2 = rt.take_paste_requests();
    assert_eq!(reqs2.len(), 1);

    rt.ime(Ime::Commit("!".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "");

    rt.key(text_key("?"));
    assert!(rt.complete_paste(reqs2[0].id, Some(ClipboardContent::new("ok"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "ok!?");
}

#[test]
fn complete_paste_with_none_cancels_wait_and_flushes_buffered_keys_immediately() {
    let mut rt = focused_first();

    // 1. Denied / empty clipboard with buffered keys releases the barrier and replays them on dt = 0.0.
    rt.key(cmd_v());
    rt.key(text_key("x"));
    rt.key(text_key("y"));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "");
    assert!(rt.has_pending_paste());
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));

    let reqs = rt.take_paste_requests();
    assert_eq!(reqs.len(), 1);
    assert!(
        rt.complete_paste(reqs[0].id, None),
        "empty completion with buffered keys queues those keys for the next frame",
    );
    assert!(!rt.has_pending_paste());
    assert_eq!(rt.next_wake(), None);

    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "xy");

    // 2. Denied / empty clipboard with no buffered keys clears the barrier without queueing frame work.
    rt.key(cmd_v());
    rt.frame(0.0);
    assert!(rt.has_pending_paste());
    let reqs2 = rt.take_paste_requests();
    assert_eq!(reqs2.len(), 1);
    assert!(!rt.complete_paste(reqs2[0].id, None));
    assert!(!rt.has_pending_paste());
    assert_eq!(rt.next_wake(), None);

    rt.key(text_key("z"));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "xyz");
}

#[test]
fn complete_paste_ignores_unknown_duplicate_and_cancelled_ids() {
    let mut rt = focused_first();

    // Unknown ids are safe no-ops.
    assert!(!rt.complete_paste(0, Some(ClipboardContent::new("nope"))));
    assert!(!rt.complete_paste(999_999, Some(ClipboardContent::new("nope"))));
    assert!(!rt.complete_paste(999_999, None));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "");

    // Duplicate completion for an already-completed id is a safe no-op.
    rt.key(cmd_v());
    rt.frame(0.0);
    let req = rt.take_paste_requests().pop().expect("paste request queued");
    assert!(rt.complete_paste(req.id, Some(ClipboardContent::new("once"))));
    assert!(!rt.complete_paste(req.id, Some(ClipboardContent::new("-dup"))));
    assert!(!rt.complete_paste(req.id, None));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "once");

    // Focus change cancels pending paste; late completion never pastes into the wrong field.
    rt.key(cmd_v());
    rt.key(text_key("stale"));
    rt.frame(0.0);
    let stale_focus = rt.take_paste_requests().pop().expect("paste request queued");
    assert!(rt.has_pending_paste());

    click(&mut rt, "second");
    rt.frame(0.0);
    assert!(!rt.has_pending_paste());
    assert_eq!(rt.next_wake(), None);
    assert!(!rt.complete_paste(stale_focus.id, Some(ClipboardContent::new("WRONG"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "once");
    assert_eq!(rt.state.second.text, "");

    // Window blur cancels pending paste cleanly.
    rt.window_focus(true);
    rt.frame(0.0);
    rt.key(cmd_v());
    rt.frame(0.0);
    let stale_blur = rt.take_paste_requests().pop().expect("paste request queued");
    assert!(rt.has_pending_paste());

    rt.window_focus(false);
    assert!(!rt.has_pending_paste());
    assert!(!rt.complete_paste(stale_blur.id, Some(ClipboardContent::new("BLUR"))));
    rt.frame(0.0);
    assert_eq!(rt.state.second.text, "");
}

#[test]
fn complete_paste_sanitizes_untrusted_html_and_supports_root_paste_handler() {
    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_system_caret_blink(None);
    rt.frame(0.0);

    // No field focused: Tx::request_paste targets the root on_paste_content handler (`target: None`).
    rt.update(|_, tx| tx.request_paste());
    let reqs = rt.take_paste_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].target, None);

    let payload = ClipboardContent::new("hi").with_html("<script>alert(1)</script><b>hi</b>");
    assert!(rt.complete_paste(reqs[0].id, Some(payload)));
    rt.frame(0.0);
    assert_eq!(rt.state.root_pasted, ["hi"]);
    assert_eq!(rt.state.root_html, [Some("<b>hi</b>".to_owned())]);
}

#[test]
fn pending_paste_arms_next_wake_until_timeout_or_completion() {
    let mut rt = focused_first();
    let t0 = rt.clock();
    rt.key(cmd_v());
    rt.key(text_key("w"));
    rt.frame(0.0);

    let reqs = rt.take_paste_requests();
    assert_eq!(reqs.len(), 1);
    assert!(rt.has_pending_paste());
    let due = rt.wake_deadline().expect("pending paste arms wake_deadline");
    assert!((due - (t0 + 0.5)).abs() < 1e-9);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));

    // Halfway through the wait, next_wake reports the remaining 250ms.
    rt.frame(0.25);
    assert!(rt.has_pending_paste());
    assert_eq!(rt.state.first.text, "");
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(250)));

    // Reaching the timeout flushes buffered keys and clears next_wake.
    rt.frame(0.25);
    assert!(!rt.has_pending_paste());
    assert_eq!(rt.next_wake(), None);
    assert_eq!(rt.state.first.text, "w");

    // A late reply for the timed-out request still delivers cleanly while focus is unchanged.
    assert!(rt.complete_paste(reqs[0].id, Some(ClipboardContent::new("-late"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "w-late");
}

#[test]
fn root_on_paste_with_el_works_with_out_of_order_completions() {
    let mut rt = Runtime::new(
        Vec::<String>::new(),
        |_: &Vec<String>, _| el().on_paste(|s: &mut Vec<String>, text, _| s.push(text.to_owned())),
        (100.0, 60.0),
        Env::default(),
    );
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.request_paste();
        tx.request_paste();
    });
    let reqs = rt.take_paste_requests();
    assert_eq!(reqs.len(), 2);

    // Completing #2 before #1 holds #2 in FIFO order until #1 arrives.
    assert!(!rt.complete_paste(reqs[1].id, Some(ClipboardContent::new("second"))));
    assert!(rt.has_pending_paste());
    assert!(rt.complete_paste(reqs[0].id, Some(ClipboardContent::new("first"))));
    assert!(!rt.has_pending_paste());

    rt.frame(0.0);
    assert_eq!(rt.state, ["first", "second"]);
}

#[test]
fn try_complete_paste_distinguishes_unmatched_idle_buffered_and_queued() {
    let mut rt = focused_first();

    // Unknown IDs return Unmatched (and PasteCompletion is also re-exported under rune::runtime).
    let unknown: rune::runtime::PasteCompletion = rt.try_complete_paste(0, None);
    assert_eq!(unknown, PasteCompletion::Unmatched);
    assert!(!unknown.is_matched());
    assert!(!unknown.queued_actions());
    assert_eq!(
        rt.try_complete_paste(999_999, Some(ClipboardContent::new("nope"))),
        PasteCompletion::Unmatched,
    );

    // Matched empty paste without buffered keys returns ResolvedIdle; repeat returns Unmatched.
    rt.key(cmd_v());
    rt.frame(0.0);
    let empty_req = rt.take_paste_requests().pop().expect("paste request queued");
    let idle = rt.try_complete_paste(empty_req.id, None);
    assert_eq!(idle, PasteCompletion::ResolvedIdle);
    assert!(idle.is_matched());
    assert!(!idle.queued_actions());
    assert!(!rt.has_pending_paste());
    assert_eq!(rt.try_complete_paste(empty_req.id, None), PasteCompletion::Unmatched);

    // Matched empty paste with buffered keys flushes them and returns Queued.
    rt.key(cmd_v());
    rt.key(text_key("k"));
    rt.frame(0.0);
    let with_key = rt.take_paste_requests().pop().expect("paste request queued");
    let queued = rt.try_complete_paste(with_key.id, None);
    assert_eq!(queued, PasteCompletion::Queued);
    assert!(queued.is_matched());
    assert!(queued.queued_actions());
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "k");

    // Matched content paste on a focused field returns Queued and inserts text.
    rt.update(|_, tx| tx.request_paste());
    let text_req = rt.take_paste_requests().pop().expect("paste request queued");
    assert_eq!(
        rt.try_complete_paste(text_req.id, Some(ClipboardContent::new("ok"))),
        PasteCompletion::Queued,
    );
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "kok");

    // Root paste handler receives sanitized HTML via try_complete_paste.
    let mut root_rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    root_rt.set_system_caret_blink(None);
    root_rt.frame(0.0);
    root_rt.update(|_, tx| tx.request_paste());
    let html_req = root_rt.take_paste_requests().pop().expect("paste request queued");
    let dirty = ClipboardContent::new("hi").with_html("<script>x()</script><b>hi</b>");
    assert_eq!(root_rt.try_complete_paste(html_req.id, Some(dirty)), PasteCompletion::Queued);
    root_rt.frame(0.0);
    assert_eq!(root_rt.state.root_html, [Some("<b>hi</b>".to_owned())]);

    // Out-of-order completion returns BufferedBehindBarrier; duplicate while buffered is Unmatched.
    rt.update(|_, tx| {
        tx.request_paste();
        tx.request_paste();
    });
    let reqs = rt.take_paste_requests();
    let buffered = rt.try_complete_paste(reqs[1].id, Some(ClipboardContent::new("!")));
    assert_eq!(buffered, PasteCompletion::BufferedBehindBarrier);
    assert!(buffered.is_matched());
    assert!(!buffered.queued_actions());
    assert_eq!(
        rt.try_complete_paste(reqs[1].id, Some(ClipboardContent::new("dup"))),
        PasteCompletion::Unmatched,
    );
    // Completing the front with None flushes the buffered paste behind it -> Queued.
    assert_eq!(rt.try_complete_paste(reqs[0].id, None), PasteCompletion::Queued);
    assert!(!rt.has_pending_paste());
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "kok!");

    // Empty completion behind another empty completion resolves idle when the barrier drains.
    rt.update(|_, tx| {
        tx.request_paste();
        tx.request_paste();
    });
    let empty_pair = rt.take_paste_requests();
    assert_eq!(
        rt.try_complete_paste(empty_pair[1].id, None),
        PasteCompletion::BufferedBehindBarrier,
    );
    assert_eq!(rt.try_complete_paste(empty_pair[0].id, None), PasteCompletion::ResolvedIdle);
    assert!(!rt.has_pending_paste());
    assert_eq!(rt.try_complete_paste(empty_pair[1].id, None), PasteCompletion::Unmatched);

    // Focus change cancels pending paste -> Unmatched.
    rt.key(cmd_v());
    rt.frame(0.0);
    let cancelled = rt.take_paste_requests().pop().expect("paste request queued");
    click(&mut rt, "second");
    rt.frame(0.0);
    assert_eq!(rt.try_complete_paste(cancelled.id, None), PasteCompletion::Unmatched);

    // Timed-out pastes stay tracked up to MAX_PENDING_PASTES (16); evicted IDs return Unmatched.
    let mut expired_ids = Vec::new();
    for _ in 0..17 {
        rt.key(cmd_v());
        rt.frame(0.0);
        let req = rt.take_paste_requests().pop().expect("paste request queued");
        expired_ids.push(req.id);
        rt.frame(0.6);
        assert!(!rt.has_pending_paste());
    }
    assert_eq!(
        rt.try_complete_paste(expired_ids[0], Some(ClipboardContent::new("evicted"))),
        PasteCompletion::Unmatched,
    );
    assert_eq!(rt.try_complete_paste(expired_ids[1], None), PasteCompletion::ResolvedIdle);
    assert_eq!(rt.try_complete_paste(expired_ids[1], None), PasteCompletion::Unmatched);
    assert_eq!(
        rt.try_complete_paste(expired_ids[2], Some(ClipboardContent::new("late"))),
        PasteCompletion::Queued,
    );
    rt.frame(0.0);
    assert_eq!(rt.state.second.text, "late");
}