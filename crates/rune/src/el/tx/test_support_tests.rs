//! Deterministic unit tests for `Tx::at`, `Tx::requested`, `Runtime::clock`, and
//! `Runtime::next_wake`.

use std::time::Duration;

use super::*;
use crate::{Cx, El, Env, LiveRegion, Runtime, el};

#[test]
fn tx_at_sets_clock_and_measures_wake_at() {
    let mut tx = Tx::at(10.0);
    assert_eq!(tx.clock(), 10.0);
    tx.wake_at(10.25);
    tx.wake_after(Duration::from_millis(500));
    tx.wake_at(9.5);
    tx.wake_at(f64::INFINITY);
    tx.wake_at(f64::NAN);

    // Iterator borrows from `tx` rather than the temporary `Requested`.
    let wakes_iter = tx.requested().wakes();
    let wakes: Vec<_> = wakes_iter.collect();
    assert_eq!(
        wakes,
        [Duration::from_millis(250), Duration::from_millis(500), Duration::ZERO],
    );
    assert_eq!(tx.requested().next_wake(), Some(Duration::ZERO));

    let tx_future = {
        let mut t = Tx::at(3.5);
        assert_eq!(t.clock(), 3.5);
        t.wake_at(4.0);
        t
    };
    assert_eq!(tx_future.requested().next_wake(), Some(Duration::from_millis(500)));
}

#[test]
fn default_tx_has_empty_requested_view_without_cold_allocation() {
    let tx = Tx::default();
    let asked: Requested<'_> = tx.requested();
    assert_eq!(tx.clock(), 0.0);
    assert_eq!(asked.wakes().count(), 0);
    assert_eq!(asked.keyed_wakes().count(), 0);
    assert_eq!(asked.next_wake(), None);
    assert!(!asked.poll());
    assert!(!asked.instant());
    assert!(!asked.settle());
    assert!(!asked.animated());
    assert!(!asked.live_only());
    assert!(!asked.local_only());
    assert_eq!(asked.focus(), None);
    assert!(!asked.blur());
    assert_eq!(asked.reveals().count(), 0);
    assert_eq!(asked.scrolls_to_bottom().count(), 0);
    assert_eq!(asked.shell(), None);
    assert_eq!(asked.title(), None);
    assert_eq!(asked.announcements().count(), 0);
    assert_eq!(asked.announcement(), None);
    assert!(tx.cold().is_none(), "reading requested() must not box TxCold");
}

#[test]
fn commit_motion_flags_reflect_runtime_precedence() {
    let mut tx = Tx::default();
    tx.instant();
    assert_eq!(
        (tx.requested().instant(), tx.requested().settle(), tx.requested().animated()),
        (true, false, false),
    );

    tx.animated();
    assert_eq!(
        (tx.requested().instant(), tx.requested().settle(), tx.requested().animated()),
        (false, false, true),
    );

    tx.instant();
    assert_eq!(
        (tx.requested().instant(), tx.requested().settle(), tx.requested().animated()),
        (true, false, false),
    );

    let mut tx = Tx::default();
    tx.settle();
    assert_eq!(
        (tx.requested().instant(), tx.requested().settle(), tx.requested().animated()),
        (true, true, false),
    );

    tx.animated();
    assert_eq!(
        (tx.requested().instant(), tx.requested().settle(), tx.requested().animated()),
        (false, true, true),
    );

    tx.instant();
    assert_eq!(
        (tx.requested().instant(), tx.requested().settle(), tx.requested().animated()),
        (true, true, false),
    );

    let mut tx = Tx::default();
    tx.animated();
    tx.settle();
    assert_eq!(
        (tx.requested().instant(), tx.requested().settle(), tx.requested().animated()),
        (true, true, false),
    );
}

#[test]
fn poll_live_only_and_local_only_flags() {
    let mut tx = Tx::at(1.0);
    tx.request_poll();
    tx.live_only();
    tx.local_only();
    let asked = tx.requested();
    assert!(asked.poll());
    assert!(asked.live_only());
    assert!(asked.local_only());
}

#[test]
fn focus_kind_precedence_and_blur() {
    let mut tx = Tx::default();
    tx.return_focus("trigger-a", false);
    tx.return_focus("trigger-b", true);
    let f = tx.requested().focus().expect("return_focus recorded");
    assert_eq!((f.key, f.ring, f.kind), ("trigger-b", true, FocusKind::Return));

    // Explicit focus wins over return_focus; later return_focus cannot overwrite it.
    tx.focus("search", true);
    tx.return_focus("trigger-c", false);
    let f = tx.requested().focus().expect("focus recorded");
    assert_eq!((f.key, f.ring, f.kind), ("search", true, FocusKind::Focus));

    tx.focus_when_shown("menu", false);
    let f = tx.requested().focus().expect("focus_when_shown recorded");
    assert_eq!((f.key, f.ring, f.kind), ("menu", false, FocusKind::WhenShown));
    assert!(!tx.requested().blur());

    // Blur suppresses a subsequent return_focus, while explicit focus still sets focus_to.
    let mut tx = Tx::default();
    tx.blur();
    tx.return_focus("trigger", true);
    assert!(tx.requested().blur());
    assert_eq!(tx.requested().focus(), None);

    tx.focus("modal-input", true);
    assert!(tx.requested().blur());
    assert_eq!(
        tx.requested().focus(),
        Some(FocusRequest::from_parts(None, "modal-input", true, FocusKind::Focus)),
    );

    tx.focus_in("row-2", "grip", true);
    assert_eq!(
        tx.requested().focus(),
        Some(FocusRequest::from_parts(Some("row-2"), "grip", true, FocusKind::Focus)),
    );

    tx.focus_and_reveal("first-error", true);
    assert_eq!(
        tx.requested().focus(),
        Some(FocusRequest::from_parts(None, "first-error", true, FocusKind::FocusAndReveal)),
    );

    tx.focus_in_and_reveal("row-2", "grip", false);
    assert_eq!(
        tx.requested().focus(),
        Some(FocusRequest::from_parts(Some("row-2"), "grip", false, FocusKind::FocusAndReveal)),
    );

    tx.focus_when_shown_in("row-3", "grip", false);
    assert_eq!(
        tx.requested().focus(),
        Some(FocusRequest::from_parts(Some("row-3"), "grip", false, FocusKind::WhenShown)),
    );

    tx.focus_when_shown_and_reveal("new-block", true);
    assert_eq!(
        tx.requested().focus(),
        Some(FocusRequest::from_parts(None, "new-block", true, FocusKind::WhenShownAndReveal)),
    );

    tx.focus_when_shown_in_and_reveal("row-4", "cell", false);
    assert_eq!(
        tx.requested().focus(),
        Some(FocusRequest::from_parts(Some("row-4"), "cell", false, FocusKind::WhenShownAndReveal)),
    );

    tx.focus_next_in("settings", true);
    assert_eq!(
        tx.requested().focus(),
        Some(FocusRequest::from_parts(Some("settings"), "", true, FocusKind::NextIn)),
    );

    tx.focus_previous_in("settings", false);
    assert_eq!(
        tx.requested().focus(),
        Some(FocusRequest::from_parts(Some("settings"), "", false, FocusKind::PreviousIn)),
    );
}

#[test]
fn reveals_and_scrolls_to_bottom_preserve_order_and_options() {
    let mut tx = Tx::default();
    tx.scroll_into_view("row-1");
    tx.scroll_into_view_in("list", "row-2");
    tx.scroll_center("row-3");
    tx.scroll_center_in_instant("list", "row-4");
    tx.scroll_center_unless_visible_in("list", "row-5");
    tx.scroll_center_highlight_in("doc", "para-1", "hit-3");
    tx.scroll_to_bottom("chat");
    tx.scroll_to_bottom_instant("log");

    let reveals: Vec<_> = tx.requested().reveals().collect();
    assert_eq!(
        reveals,
        [
            RevealRequest::from_parts(None, "row-1", None, false, false, false),
            RevealRequest::from_parts(Some("list"), "row-2", None, false, false, false),
            RevealRequest::from_parts(None, "row-3", None, true, false, true),
            RevealRequest::from_parts(Some("list"), "row-4", None, true, false, false),
            RevealRequest::from_parts(Some("list"), "row-5", None, true, true, true),
            RevealRequest::from_parts(Some("doc"), "para-1", Some("hit-3"), true, false, true),
        ],
    );
    let bottoms: Vec<_> = tx.requested().scrolls_to_bottom().collect();
    assert_eq!(bottoms, [("chat", true), ("log", false)]);
}

#[test]
fn shell_title_and_announcements_match_runtime_coalescing() {
    let mut tx = Tx::default();
    tx.close_window();
    assert_eq!(tx.requested().shell(), Some(Shell::Close));
    tx.quit();
    tx.close_window();
    assert_eq!(tx.requested().shell(), Some(Shell::Quit));
    tx.relaunch();
    tx.quit();
    assert_eq!(tx.requested().shell(), Some(Shell::Relaunch));

    tx.set_title("Draft");
    tx.set_title("Saved");
    assert_eq!(tx.requested().title(), Some("Saved"));

    tx.announce("", LiveRegion::Polite);
    tx.announce("   ", LiveRegion::Assertive);
    tx.announce("ignored", LiveRegion::Off);
    assert_eq!(tx.requested().announcement(), None);
    assert_eq!(tx.requested().announcements().count(), 0);

    tx.announce("First", LiveRegion::Polite);
    tx.announce("Second", LiveRegion::Assertive);
    let all: Vec<_> = tx.requested().announcements().collect();
    assert_eq!(all, [("First", LiveRegion::Polite), ("Second", LiveRegion::Assertive)]);
    assert_eq!(tx.requested().announcement(), Some(("Second", LiveRegion::Assertive)));
}

#[test]
fn keyed_wakes_coalesce_and_participate_in_next_wake() {
    const DEBOUNCE: WakeKey = WakeKey::new(1);
    const POLL: WakeKey = WakeKey::new(2);
    const CANCELLED: WakeKey = WakeKey::new(3);

    let mut tx = Tx::at(10.0);
    tx.wake_after(Duration::from_millis(500));
    tx.wake_after_key(DEBOUNCE, Duration::from_millis(50));
    tx.wake_after_key(DEBOUNCE, Duration::from_millis(200));
    tx.wake_at_key(POLL, 10.125);
    tx.wake_at_key(CANCELLED, 10.01);
    tx.cancel_wake(CANCELLED);

    let keyed: Vec<_> = tx.requested().keyed_wakes().collect();
    assert_eq!(
        keyed,
        [
            KeyedWakeRequest::from_parts(DEBOUNCE, KeyedWakeKind::After(Duration::from_millis(200))),
            KeyedWakeRequest::from_parts(POLL, KeyedWakeKind::At(10.125)),
            KeyedWakeRequest::from_parts(CANCELLED, KeyedWakeKind::Cancel),
        ],
    );
    assert_eq!(tx.requested().next_wake(), Some(Duration::from_millis(125)));

    // Cancelling POLL via non-finite wake_at_key leaves DEBOUNCE (200ms) as soonest.
    tx.wake_at_key(POLL, f64::INFINITY);
    assert_eq!(tx.requested().next_wake(), Some(Duration::from_millis(200)));

    // Cancelling DEBOUNCE leaves the unkeyed 500ms wake.
    tx.cancel_wake(DEBOUNCE);
    assert_eq!(tx.requested().next_wake(), Some(Duration::from_millis(500)));
}

#[test]
fn standalone_poll_unit_test_without_window() {
    const IDLE: Duration = Duration::from_millis(250);
    const BUSY: Duration = Duration::from_millis(16);

    struct State {
        pending: u32,
        rebuilt_at: f64,
        selected: Option<&'static str>,
    }

    fn poll(s: &mut State, tx: &mut Tx) -> bool {
        let now = tx.clock();
        let mut changed = false;
        if s.pending > 0 && now - s.rebuilt_at >= 0.1 {
            s.pending = 0;
            s.rebuilt_at = now;
            changed = true;
            if let Some(key) = s.selected.take() {
                tx.scroll_into_view_in("list", key);
                tx.announce("Selection updated", LiveRegion::Polite);
            }
        }
        tx.wake_after(if s.pending > 0 { BUSY } else { IDLE });
        changed
    }

    let mut state = State { pending: 3, rebuilt_at: 1.0, selected: Some("row-55") };

    let mut tx = Tx::at(1.05);
    assert!(!poll(&mut state, &mut tx));
    assert_eq!(tx.requested().next_wake(), Some(BUSY));
    assert_eq!(tx.requested().reveals().count(), 0);

    let mut tx = Tx::at(1.1);
    assert!(poll(&mut state, &mut tx));
    assert_eq!(tx.requested().next_wake(), Some(IDLE));
    let reveals: Vec<_> = tx.requested().reveals().collect();
    assert_eq!(reveals.len(), 1);
    assert_eq!((reveals[0].scope, reveals[0].key), (Some("list"), "row-55"));
    assert_eq!(tx.requested().announcement(), Some(("Selection updated", LiveRegion::Polite)));
}

#[test]
fn runtime_clock_and_next_wake_step_poll_cadence() {
    fn view(_: &Vec<f64>, _: &mut Cx<Vec<f64>>) -> El { el() }
    fn poll(seen: &mut Vec<f64>, clock: f64, tx: &mut Tx) -> bool {
        seen.push(clock);
        if seen.len() < 3 {
            tx.wake_after(Duration::from_millis(125));
        }
        false
    }

    let mut rt = Runtime::new(Vec::new(), view, (100.0, 100.0), Env::new(true, 1.0));
    assert_eq!(rt.clock(), 0.0);
    assert_eq!(rt.next_wake(), None);

    rt.poll = Some(poll);
    rt.frame(0.0);
    assert_eq!(rt.clock(), 0.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(125)));

    while let Some(wait) = rt.next_wake() {
        assert!(!wait.is_zero());
        rt.frame(wait.as_secs_f64());
        assert!(rt.state.len() <= 4, "stepping by next_wake must terminate");
    }
    assert_eq!(rt.state, [0.0, 0.125, 0.25]);
    assert_eq!(rt.clock(), 0.25);
    assert_eq!(rt.next_wake(), None);

    // Already-due deadline reports Duration::ZERO.
    const K: WakeKey = WakeKey::new(9);
    rt.poll = None;
    rt.frame(0.75);
    assert_eq!(rt.clock(), 1.0);
    rt.update(|_, tx| tx.wake_at_key(K, 0.5));
    rt.schedule_pending_wakes();
    assert_eq!(rt.next_wake(), Some(Duration::ZERO));
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None);

    // Sub-nanosecond future deadline reports at least 1ns so a stepping loop always advances.
    let sub_ns_due = 1.0 + 1e-12;
    assert!(sub_ns_due > rt.clock());
    rt.update(|_, tx| tx.wake_at_key(K, sub_ns_due));
    rt.schedule_pending_wakes();
    assert_eq!(rt.next_wake(), Some(Duration::from_nanos(1)));
    let step = rt.next_wake().expect("pending sub-ns wake");
    rt.frame(step.as_secs_f64());
    assert!(rt.clock() >= sub_ns_due);
    assert_eq!(rt.next_wake(), None);
}

#[test]
fn el_and_tx_sizes_stay_within_budget() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}
