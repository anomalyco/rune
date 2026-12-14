//! Unit tests for bounded FIFO paste queueing and keystroke ordering across async clipboard reads.

use super::*;
use crate::runtime::EditAction;
use crate::{
    ClipboardContent, Cx, El, Env, Ime, Key, KeyEvent, KeyModifierState, KeyPlatform, Mods,
    PhysicalInput, PhysicalKeyCode, Runtime, TextEdit, TextStyle, col, text_input,
};

#[derive(Default)]
struct State {
    first: TextEdit,
    second: TextEdit,
    submitted: Vec<String>,
    root_pasted: Vec<String>,
    app_keys: Vec<(Key, KeyModifierState)>,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    col()
        .size(300.0, 200.0)
        .on_paste(|s: &mut State, text, _| s.root_pasted.push(text.to_owned()))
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
fn cmd_v_followed_immediately_by_abc_preserves_pasted_before_typed_text() {
    // 1. Same-frame Cmd+V followed immediately by "a", "b", "c".
    let mut rt = focused_first();
    rt.key(cmd_v());
    rt.key(text_key("a"));
    rt.key(text_key("b"));
    rt.key(text_key("c"));
    rt.frame(0.0);

    // Keys must wait behind the in-flight clipboard read rather than landing ahead of the paste.
    assert_eq!(rt.state.first.text, "");
    assert_eq!(rt.edit.paste_queue.pending_len(), 1);
    assert_eq!(rt.edit.paste_queue.buffered_len(), 3);
    let req = rt.edit.paste_queue.pop_outbound().expect("paste read queued");
    assert!(req.target.is_some());

    // Async clipboard reply resolves the paste first, then replays "abc" in FIFO order.
    assert!(rt.paste_result_queued(req.id, Some(ClipboardContent::new("PASTE-"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "PASTE-abc");
    assert_eq!(rt.edit.paste_queue.pending_len(), 0);
    assert_eq!(rt.edit.paste_queue.buffered_len(), 0);

    // 2. Cross-frame race: Cmd+V runs in frame 1; "d", "e" arrive in frame 2 before the worker
    //    replies; "f" is queued in frame 3's queue just before receive_core delivers the reply.
    rt.state.first.clear();
    rt.frame(0.0);

    rt.key(cmd_v());
    rt.frame(0.0);
    let req2 = rt.edit.paste_queue.pop_outbound().expect("second paste read queued");

    rt.key(text_key("d"));
    rt.key(text_key("e"));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "", "cross-frame keys wait while paste is in flight");
    assert_eq!(rt.edit.paste_queue.buffered_len(), 2);

    // Another key arrives in the queue before the clipboard reply lands in the same turn.
    rt.key(text_key("f"));
    assert!(rt.paste_result_queued(req2.id, Some(ClipboardContent::new("CLIP:"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "CLIP:def");
}

#[test]
fn cmd_v_followed_immediately_by_enter_and_ime_preserves_order() {
    // 1. Cmd+V followed immediately by Enter submits the pasted content, never an empty field.
    let mut rt = focused_first();
    rt.key(cmd_v());
    rt.key(enter_key());
    rt.frame(0.0);
    assert!(rt.state.submitted.is_empty(), "Enter must not submit before paste resolves");
    let req = rt.edit.paste_queue.pop_outbound().expect("paste read queued");

    assert!(rt.paste_result_queued(req.id, Some(ClipboardContent::new("ship it"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "ship it");
    assert_eq!(rt.state.submitted, ["ship it"]);

    // 2. IME commit arriving while a paste is in flight lands after the pasted text.
    rt.state.first.clear();
    rt.frame(0.0);
    rt.key(cmd_v());
    rt.ime(Ime::Commit("世界".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "");
    let req2 = rt.edit.paste_queue.pop_outbound().expect("paste read queued");
    assert!(rt.paste_result_queued(req2.id, Some(ClipboardContent::new("你好"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "你好世界");
}

#[test]
fn back_to_back_cmd_v_requests_queue_fifo_and_preserve_interleaved_keys() {
    // 1. Back-to-back physical Cmd+V presses with key releases in between both enqueue in FIFO order.
    let mut rt = focused_first();
    let mods = primary_mods();
    let press_v = |rt: &mut Runtime<State>| {
        rt.physical_with_fallback(
            PhysicalInput::Key {
                key: PhysicalKeyCode::KeyV,
                mods,
                pressed: true,
                repeat: false,
                text: None,
                consumed_mods: Default::default(),
            },
            Some(cmd_v()),
        );
        rt.physical_with_fallback(
            PhysicalInput::Key {
                key: PhysicalKeyCode::KeyV,
                mods,
                pressed: false,
                repeat: false,
                text: None,
                consumed_mods: Default::default(),
            },
            None,
        );
    };

    press_v(&mut rt);
    press_v(&mut rt);
    rt.key(text_key("!"));
    rt.frame(0.0);

    assert_eq!(rt.edit.paste_queue.outbound_len(), 2, "both back-to-back pastes must enqueue");
    let first = rt.edit.paste_queue.pop_outbound().unwrap();
    let second = rt.edit.paste_queue.pop_outbound().unwrap();
    assert!(first.id < second.id);
    assert_eq!(rt.edit.paste_queue.pending_len(), 2);
    assert_eq!(rt.edit.paste_queue.buffered_len(), 1);

    // Even if the second async reply arrives first (e.g. racing web Promises), delivery stays FIFO.
    assert!(!rt.paste_result_queued(second.id, Some(ClipboardContent::new("[2]"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "", "second paste waits for first in FIFO order");

    assert!(rt.paste_result_queued(first.id, Some(ClipboardContent::new("[1]"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "[1][2]!");
    assert_eq!(rt.edit.paste_queue.pending_len(), 0);

    // 2. Interleaved Cmd+V, "a", Cmd+V, "b" preserves exact sequence [P1]a[P2]b.
    rt.state.first.clear();
    rt.frame(0.0);
    rt.key(cmd_v());
    rt.key(text_key("a"));
    rt.key(cmd_v());
    rt.key(text_key("b"));
    rt.frame(0.0);

    assert_eq!(rt.edit.paste_queue.outbound_len(), 1, "second Cmd+V stays behind buffered 'a'");
    let p1 = rt.edit.paste_queue.pop_outbound().unwrap();
    assert!(rt.paste_result_queued(p1.id, Some(ClipboardContent::new("[P1]"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "[P1]a");
    let p2 = rt.edit.paste_queue.pop_outbound().expect("replayed second Cmd+V queued paste #2");
    assert_eq!(rt.edit.paste_queue.buffered_len(), 1, "'b' stays buffered behind paste #2");
    assert!(rt.paste_result_queued(p2.id, Some(ClipboardContent::new("[P2]"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "[P1]a[P2]b");

    // 3. Back-to-back Tx::request_paste and EditAction::Paste both queue in FIFO order.
    rt.state.first.clear();
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.request_paste();
        tx.request_paste();
    });
    assert_eq!(rt.edit.paste_queue.outbound_len(), 2);
    let a = rt.edit.paste_queue.pop_outbound().unwrap();
    let b = rt.edit.paste_queue.pop_outbound().unwrap();
    assert!(rt.paste_result_queued(a.id, Some(ClipboardContent::new("tx1+"))));
    assert!(rt.paste_result_queued(b.id, Some(ClipboardContent::new("tx2"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "tx1+tx2");

    rt.state.first.clear();
    rt.frame(0.0);
    assert!(rt.perform_edit_action(EditAction::Paste));
    assert!(rt.perform_edit_action(EditAction::Paste));
    assert_eq!(rt.edit.paste_queue.outbound_len(), 2);
    let e1 = rt.edit.paste_queue.pop_outbound().unwrap();
    let e2 = rt.edit.paste_queue.pop_outbound().unwrap();
    assert!(rt.paste_result_queued(e1.id, Some(ClipboardContent::new("ed1+"))));
    assert!(rt.paste_result_queued(e2.id, Some(ClipboardContent::new("ed2"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "ed1+ed2");
}

#[test]
fn focus_change_blur_and_close_cancel_stale_pending_paste_cleanly() {
    // 1. Focus move to another field cancels stale pending paste; late reply never leaks and
    //    typing in the new field works immediately.
    let mut rt = focused_first();
    rt.key(cmd_v());
    rt.key(text_key("x"));
    rt.frame(0.0);
    let stale_focus = rt.edit.paste_queue.pop_outbound().expect("paste queued");
    assert_eq!(rt.edit.paste_queue.pending_len(), 1);
    assert_eq!(rt.edit.paste_queue.buffered_len(), 1);

    click(&mut rt, "second");
    rt.frame(0.0);
    assert_eq!(rt.edit.paste_queue.pending_len(), 0, "focus move cancels pending paste");
    assert_eq!(rt.edit.paste_queue.buffered_len(), 0, "stale buffered keys are discarded");
    assert_eq!(rt.wake_deadline(), None);
    assert!(!rt.paste_result_queued(stale_focus.id, Some(ClipboardContent::new("STALE"))));
    rt.key(text_key("ok"));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "");
    assert_eq!(rt.state.second.text, "ok");

    // 2. Window blur cancels pending paste cleanly; late reply is dropped and refocused typing works.
    click(&mut rt, "first");
    rt.frame(0.0);
    rt.window_focus(true);
    rt.frame(0.0);
    rt.key(cmd_v());
    rt.key(text_key("z"));
    rt.frame(0.0);
    let stale_blur = rt.edit.paste_queue.pop_outbound().expect("paste queued");
    assert_eq!(rt.edit.paste_queue.pending_len(), 1);

    rt.window_focus(false);
    assert_eq!(rt.edit.paste_queue.pending_len(), 0, "window blur cancels pending paste");
    assert_eq!(rt.edit.paste_queue.buffered_len(), 0);
    assert!(!rt.paste_result_queued(stale_blur.id, Some(ClipboardContent::new("STALE-BLUR"))));
    rt.window_focus(true);
    rt.frame(0.0);
    rt.key(text_key("fresh"));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "fresh");

    // 3. Close / hide wind-down (`keys_lost`) cancels pending paste cleanly.
    rt.key(cmd_v());
    rt.key(text_key("q"));
    rt.frame(0.0);
    let stale_close = rt.edit.paste_queue.pop_outbound().expect("paste queued");
    assert_eq!(rt.edit.paste_queue.pending_len(), 1);
    rt.keys_lost();
    assert_eq!(rt.edit.paste_queue.pending_len(), 0, "keys_lost cancels pending paste");
    assert_eq!(rt.edit.paste_queue.buffered_len(), 0);
    assert!(!rt.paste_result_queued(stale_close.id, Some(ClipboardContent::new("STALE-CLOSE"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "fresh");
}

#[test]
fn timeout_and_empty_error_replies_flush_queued_keys_without_loss() {
    // 1. Empty / failed clipboard read immediately releases buffered keys without waiting for timeout.
    let mut rt = focused_first();
    rt.key(cmd_v());
    rt.key(text_key("a"));
    rt.key(text_key("b"));
    rt.key(text_key("c"));
    rt.frame(0.0);
    let empty_req = rt.edit.paste_queue.pop_outbound().expect("paste queued");
    assert_eq!(rt.state.first.text, "");
    assert_eq!(rt.edit.paste_queue.buffered_len(), 3);

    assert!(
        rt.paste_result_queued(empty_req.id, None),
        "empty/error reply with buffered keys wakes next frame",
    );
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "abc");
    assert_eq!(rt.edit.paste_queue.pending_len(), 0);
    assert_eq!(rt.wake_deadline(), None);

    // 2. Slow clipboard read times out on the logical clock (`PASTE_WAIT_TIMEOUT_SECS`),
    //    flushes buffered keys without loss, and still pastes cleanly when the late reply arrives.
    rt.state.first.clear();
    rt.frame(0.0);
    let start_clock = rt.clock;
    rt.key(cmd_v());
    rt.key(text_key("x"));
    rt.key(text_key("y"));
    rt.key(text_key("z"));
    rt.frame(0.0);
    let slow_req = rt.edit.paste_queue.pop_outbound().expect("paste queued");
    assert_eq!(rt.state.first.text, "");
    let due = rt.wake_deadline().expect("paste timeout arms wake_deadline");
    assert!((due - (start_clock + PASTE_WAIT_TIMEOUT_SECS)).abs() < 1e-9);

    // Halfway before timeout: still waiting.
    rt.frame(PASTE_WAIT_TIMEOUT_SECS * 0.5);
    assert_eq!(rt.state.first.text, "");
    assert_eq!(rt.edit.paste_queue.pending_len(), 1);
    assert_eq!(rt.edit.paste_queue.expired_len(), 0);

    // Reaching timeout releases the keystroke barrier, delivers "xyz" in FIFO order, and keeps
    // the timed-out id in `expired` for a late slow-clipboard reply.
    rt.frame(PASTE_WAIT_TIMEOUT_SECS * 0.5);
    assert_eq!(rt.state.first.text, "xyz");
    assert_eq!(rt.edit.paste_queue.pending_len(), 0);
    assert_eq!(rt.edit.paste_queue.buffered_len(), 0);
    assert_eq!(rt.edit.paste_queue.expired_len(), 1);
    assert_eq!(rt.wake_deadline(), None);

    // Late clipboard reply arriving after 0.5 s still pastes cleanly into the same target.
    assert!(rt.paste_result_queued(slow_req.id, Some(ClipboardContent::new("-LATE"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "xyz-LATE");
    assert_eq!(rt.edit.paste_queue.expired_len(), 0);
    // Duplicate reply for the already-resolved expired id is ignored.
    assert!(!rt.paste_result_queued(slow_req.id, Some(ClipboardContent::new("-DUP"))));

    // 3. Empty/error late reply after timeout is a clean no-op and clears the expired entry.
    rt.key(cmd_v());
    rt.frame(0.0);
    let late_empty = rt.edit.paste_queue.pop_outbound().expect("paste queued");
    rt.frame(PASTE_WAIT_TIMEOUT_SECS);
    assert_eq!(rt.edit.paste_queue.expired_len(), 1);
    assert!(!rt.paste_result_queued(late_empty.id, None));
    assert_eq!(rt.edit.paste_queue.expired_len(), 0);
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "xyz-LATE");
}

#[test]
fn cancel_clears_expired_pastes_so_late_replies_never_leak() {
    // 1. Focus move after timeout clears `expired` so late reply never pastes into wrong field.
    let mut rt = focused_first();
    rt.key(cmd_v());
    rt.frame(0.0);
    let req_focus = rt.edit.paste_queue.pop_outbound().expect("paste queued");
    rt.frame(PASTE_WAIT_TIMEOUT_SECS);
    assert_eq!(rt.edit.paste_queue.pending_len(), 0);
    assert_eq!(rt.edit.paste_queue.expired_len(), 1);

    click(&mut rt, "second");
    rt.frame(0.0);
    assert_eq!(rt.edit.paste_queue.expired_len(), 0, "focus move clears expired paste");
    assert!(!rt.paste_result_queued(req_focus.id, Some(ClipboardContent::new("WRONG-FIELD"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "");
    assert_eq!(rt.state.second.text, "");

    // 2. Window blur after timeout clears `expired` cleanly.
    click(&mut rt, "first");
    rt.frame(0.0);
    rt.window_focus(true);
    rt.frame(0.0);
    rt.key(cmd_v());
    rt.frame(0.0);
    let req_blur = rt.edit.paste_queue.pop_outbound().expect("paste queued");
    rt.frame(PASTE_WAIT_TIMEOUT_SECS);
    assert_eq!(rt.edit.paste_queue.expired_len(), 1);

    rt.window_focus(false);
    assert_eq!(rt.edit.paste_queue.expired_len(), 0, "window blur clears expired paste");
    rt.window_focus(true);
    rt.frame(0.0);
    assert!(!rt.paste_result_queued(req_blur.id, Some(ClipboardContent::new("STALE-BLUR"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "");

    // 3. Close / hide (`keys_lost`) after timeout clears `expired` cleanly.
    rt.key(cmd_v());
    rt.frame(0.0);
    let req_close = rt.edit.paste_queue.pop_outbound().expect("paste queued");
    rt.frame(PASTE_WAIT_TIMEOUT_SECS);
    assert_eq!(rt.edit.paste_queue.expired_len(), 1);

    rt.keys_lost();
    assert_eq!(rt.edit.paste_queue.expired_len(), 0, "keys_lost clears expired paste");
    assert!(!rt.paste_result_queued(req_close.id, Some(ClipboardContent::new("STALE-CLOSE"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "");
}

#[test]
fn paste_queue_and_key_buffer_stay_bounded_without_losing_keys() {
    // 1. Pending paste queue is bounded to MAX_PENDING_PASTES.
    let mut rt = focused_first();
    for _ in 0..(MAX_PENDING_PASTES + 5) {
        rt.key(cmd_v());
    }
    rt.frame(0.0);
    assert_eq!(rt.edit.paste_queue.pending_len(), MAX_PENDING_PASTES);
    assert_eq!(rt.edit.paste_queue.outbound_len(), MAX_PENDING_PASTES);
    rt.cancel_pending_pastes();

    // 2. Exceeding MAX_BUFFERED_ACTIONS flushes all buffered keys plus the overflowing key in
    //    FIFO order without dropping any keystroke, and still pastes the late clipboard reply.
    rt.key(cmd_v());
    for i in 0..=MAX_BUFFERED_ACTIONS {
        let ch = if i == 0 {
            "A"
        } else if i == MAX_BUFFERED_ACTIONS {
            "Z"
        } else {
            "m"
        };
        rt.key(text_key(ch));
    }
    rt.frame(0.0);
    assert_eq!(rt.edit.paste_queue.pending_len(), 0, "overflow releases stuck paste wait");
    assert_eq!(rt.edit.paste_queue.buffered_len(), 0);
    assert_eq!(rt.edit.paste_queue.expired_len(), 1);
    assert_eq!(rt.state.first.text.len(), MAX_BUFFERED_ACTIONS + 1);
    assert!(rt.state.first.text.starts_with('A'));
    assert!(rt.state.first.text.ends_with('Z'));

    let overflow_req = rt
        .edit
        .paste_queue
        .pop_outbound()
        .expect("overflowed paste request remains deliverable");
    assert!(rt.paste_result_queued(
        overflow_req.id,
        Some(ClipboardContent::new("-LATE")),
    ));
    rt.frame(0.0);
    assert!(rt.state.first.text.ends_with("Z-LATE"));
    assert_eq!(rt.edit.paste_queue.expired_len(), 0);

    // 3. Expired-paste tracking stays bounded to MAX_PENDING_PASTES (evicting oldest).
    rt.state.first.clear();
    rt.frame(0.0);
    let mut expired_ids = Vec::new();
    for _ in 0..MAX_PENDING_PASTES {
        rt.key(cmd_v());
    }
    rt.frame(0.0);
    while let Some(req) = rt.edit.paste_queue.pop_outbound() {
        expired_ids.push(req.id);
    }
    rt.frame(PASTE_WAIT_TIMEOUT_SECS);
    assert_eq!(rt.edit.paste_queue.pending_len(), 0);
    assert_eq!(rt.edit.paste_queue.expired_len(), MAX_PENDING_PASTES);

    rt.key(cmd_v());
    rt.frame(0.0);
    let newest = rt.edit.paste_queue.pop_outbound().expect("new paste queued");
    rt.frame(PASTE_WAIT_TIMEOUT_SECS);
    assert_eq!(rt.edit.paste_queue.expired_len(), MAX_PENDING_PASTES);
    assert!(!rt.paste_result_queued(expired_ids[0], Some(ClipboardContent::new("EVICTED"))));
    assert!(rt.paste_result_queued(newest.id, Some(ClipboardContent::new("KEPT"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "KEPT");
    assert_eq!(rt.edit.paste_queue.expired_len(), MAX_PENDING_PASTES - 1);
}

#[test]
fn memory_clipboard_delivers_back_to_back_pastes_and_following_keys_in_order() {
    let board = crate::clipboard::memory();
    board.set_text("HI:");
    let mut rt = focused_first();
    rt.use_clipboard(&board);

    rt.key(cmd_v());
    rt.key(cmd_v());
    rt.key(text_key("a"));
    rt.key(text_key("b"));
    rt.key(text_key("c"));
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "HI:HI:abc");
    assert_eq!(rt.edit.paste_queue.pending_len(), 0);
}

#[test]
fn extended_modifier_paste_chord_buffers_behind_inflight_paste_and_reaches_on_key() {
    let mut rt = focused_first();
    rt.set_key_platform(KeyPlatform::Linux);
    rt.on_key = Some(|s, ev, tx| {
        s.app_keys.push((ev.key.clone(), tx.key_modifier_state()));
        true
    });

    let ctrl_v = KeyEvent {
        key: Key::Text("v".into()),
        mods: Mods { ctrl: true, ..Mods::default() },
    };
    let hyper = KeyModifierState::default().with_hyper(true);

    // 1. Same-turn Ctrl+V followed by Ctrl+Hyper+V (with Hyper released before frame drain,
    //    exercising `queued.mods_snapshot` resolution in `should_buffer`).
    rt.key(ctrl_v.clone());
    rt.set_key_modifier_state(hyper);
    rt.key(ctrl_v.clone());
    rt.set_key_modifier_state(KeyModifierState::default());
    rt.frame(0.0);

    assert_eq!(rt.edit.paste_queue.pending_len(), 1, "only real Ctrl+V enqueues a paste");
    assert_eq!(rt.edit.paste_queue.outbound_len(), 1, "Ctrl+Hyper+V must not enqueue a second PasteRequest");
    assert_eq!(rt.edit.paste_queue.buffered_len(), 1, "Ctrl+Hyper+V must buffer behind the paste barrier");
    assert!(rt.state.app_keys.is_empty(), "buffered Ctrl+Hyper+V must wait for paste resolution");

    let req = rt.edit.paste_queue.pop_outbound().expect("first paste queued");
    assert!(rt.paste_result_queued(req.id, Some(ClipboardContent::new("CLIP"))));
    rt.frame(0.0);

    assert_eq!(rt.state.first.text, "CLIP");
    assert_eq!(rt.edit.paste_queue.pending_len(), 0);
    assert_eq!(rt.edit.paste_queue.outbound_len(), 0);
    assert_eq!(rt.edit.paste_queue.buffered_len(), 0);
    assert_eq!(rt.state.app_keys, [(Key::Text("v".into()), hyper)]);

    // 2. Cross-frame: while a real Ctrl+V is in flight, live `key_modifier_state` with Hyper held
    //    buffers Ctrl+Hyper+V (`mods_snapshot: None`) and delivers it only after resolution.
    rt.state.first.clear();
    rt.state.app_keys.clear();
    rt.frame(0.0);

    rt.key(ctrl_v.clone());
    rt.frame(0.0);
    let req2 = rt.edit.paste_queue.pop_outbound().expect("second paste queued");

    rt.set_key_modifier_state(hyper);
    rt.key(ctrl_v);
    rt.frame(0.0);
    assert_eq!(rt.edit.paste_queue.outbound_len(), 0, "no second PasteRequest enqueued");
    assert_eq!(rt.edit.paste_queue.buffered_len(), 1, "cross-frame Ctrl+Hyper+V buffered");
    assert!(rt.state.app_keys.is_empty());

    assert!(rt.paste_result_queued(req2.id, Some(ClipboardContent::new("NEXT"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "NEXT");
    assert_eq!(rt.edit.paste_queue.pending_len(), 0);
    assert_eq!(rt.edit.paste_queue.buffered_len(), 0);
    assert_eq!(rt.state.app_keys, [(Key::Text("v".into()), hyper)]);
}

#[test]
fn edit_action_paste_orders_keystrokes_routes_unfocused_and_rejects_non_editable() {
    // 1. Focused text_input: EditAction::Paste queues a PasteRequest and buffers subsequent
    //    keystrokes behind the paste barrier so pasted text lands before typed characters.
    let mut rt = focused_first();
    assert!(rt.perform_edit_action(EditAction::Paste));
    rt.key(text_key("x"));
    rt.key(text_key("y"));
    rt.frame(0.0);

    assert_eq!(rt.state.first.text, "", "typed keys must wait behind EditAction::Paste barrier");
    assert_eq!(rt.edit.paste_queue.pending_len(), 1);
    assert_eq!(rt.edit.paste_queue.buffered_len(), 2);
    let req = rt.edit.paste_queue.pop_outbound().expect("EditAction::Paste queued request");
    assert!(req.target.is_some());

    assert!(rt.paste_result_queued(req.id, Some(ClipboardContent::new("[WM]"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "[WM]xy");
    assert_eq!(rt.edit.paste_queue.pending_len(), 0);
    assert_eq!(rt.edit.paste_queue.buffered_len(), 0);

    // 2. Unfocused with root App::on_paste: EditAction::Paste queues target=None and delivers to
    //    the app-level paste handler.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    assert!(rt.perform_edit_action(EditAction::Paste));
    let app_req = rt.edit.paste_queue.pop_outbound().expect("unfocused paste queued");
    assert!(app_req.target.is_none());
    assert!(rt.paste_result_queued(app_req.id, Some(ClipboardContent::new("from-wm-paste"))));
    rt.frame(0.0);
    assert_eq!(rt.state.root_pasted, ["from-wm-paste"]);

    // 3. Disabled and read-only fields without an app-level on_paste handler return false and
    //    queue nothing.
    #[derive(Default)]
    struct NonEditable {
        disabled_edit: TextEdit,
        readonly_edit: TextEdit,
        disable_first: bool,
    }
    fn non_editable_view(s: &NonEditable, _: &mut Cx<NonEditable>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(300.0, 200.0)
            .child(
                text_input(&s.disabled_edit, style)
                    .single_line()
                    .key("disabled")
                    .size(200.0, 32.0)
                    .disabled(s.disable_first)
                    .on_edit(|s: &mut NonEditable| &mut s.disabled_edit),
            )
            .child(
                text_input(&s.readonly_edit, style)
                    .single_line()
                    .key("readonly")
                    .size(200.0, 32.0)
                    .read_only(true)
                    .on_edit(|s: &mut NonEditable| &mut s.readonly_edit),
            )
    }

    let mut locked = Runtime::new(
        NonEditable::default(),
        non_editable_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    locked.set_system_caret_blink(None);
    locked.frame(0.0);

    locked.update(|_, tx| tx.focus("disabled", false));
    locked.frame(0.0);
    locked.update(|s, _| s.disable_first = true);
    locked.frame(0.0);
    assert!(!locked.perform_edit_action(EditAction::Paste));
    assert_eq!(locked.edit.paste_queue.outbound_len(), 0);
    assert_eq!(locked.edit.paste_queue.pending_len(), 0);

    locked.update(|_, tx| tx.focus("readonly", false));
    locked.frame(0.0);
    assert!(!locked.perform_edit_action(EditAction::Paste));
    assert_eq!(locked.edit.paste_queue.outbound_len(), 0);
    assert_eq!(locked.edit.paste_queue.pending_len(), 0);
}

#[test]
fn edit_action_paste_flushes_earlier_queued_keys_before_arming_barrier() {
    let mut rt = focused_first();
    // Queue 'a' without running a frame first, then trigger EditAction::Paste (as WM_PASTE does)
    // followed by 'b' before the next frame. 'a' must commit ahead of the paste while 'b' waits
    // behind the paste barrier so the final text is "a[WM]b" rather than "[WM]ab".
    rt.key(text_key("a"));
    assert!(rt.perform_edit_action(EditAction::Paste));
    rt.key(text_key("b"));
    rt.frame(0.0);

    assert_eq!(rt.state.first.text, "a", "key queued before EditAction::Paste must commit first");
    assert_eq!(rt.edit.paste_queue.pending_len(), 1);
    assert_eq!(rt.edit.paste_queue.buffered_len(), 1, "key queued after EditAction::Paste must buffer");
    let req = rt.edit.paste_queue.pop_outbound().expect("EditAction::Paste queued request");
    assert!(req.target.is_some());

    assert!(rt.paste_result_queued(req.id, Some(ClipboardContent::new("[WM]"))));
    rt.frame(0.0);
    assert_eq!(rt.state.first.text, "a[WM]b");
    assert_eq!(rt.edit.paste_queue.pending_len(), 0);
    assert_eq!(rt.edit.paste_queue.buffered_len(), 0);
}
