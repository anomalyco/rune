use std::time::Duration;

use rune_core::time::Instant;

use super::super::super::xim::{ImeEvent, XimDrainedEvent};
use super::{ImeSpotGate, SPOT_DEFER_TIMEOUT};

const WIN: u32 = 0x42;

fn drain_all(gate: &mut ImeSpotGate, now: Instant) -> Vec<(u32, i16, i16)> {
    let mut out = Vec::new();
    gate.drain_ready_spots(now, |w, x, y| {
        out.push((w, x, y));
        true
    });
    out
}

#[test]
fn idle_spot_flushes_immediately_coalesces_and_deduplicates() {
    let t0 = rune_core::time::now();
    let mut gate = ImeSpotGate::default();
    assert!(!gate.has_pending_spots());
    assert_eq!(gate.next_timeout(t0, |_| true), None);

    gate.queue_spot(WIN, 10, 20);
    gate.queue_spot(WIN, 14, 20);
    assert!(gate.has_ready_spot(t0, |_| true));
    assert_eq!(drain_all(&mut gate, t0), vec![(WIN, 14, 20)]);
    assert!(!gate.has_pending_spots());

    // Duplicate of the last-sent spot is dropped without queueing.
    gate.queue_spot(WIN, 14, 20);
    assert!(!gate.has_pending_spots());

    // Moving away and back while deferred cancels the redundant update.
    gate.on_filtered_key_press(WIN, t0);
    gate.queue_spot(WIN, 30, 20);
    assert!(gate.has_pending_spots());
    gate.queue_spot(WIN, 14, 20);
    assert!(!gate.has_pending_spots());
    assert_eq!(gate.next_timeout(t0, |_| true), None);
}

#[test]
fn defers_spot_while_filtered_key_is_in_flight_then_flushes_on_replay() {
    let t0 = rune_core::time::now();
    let mut gate = ImeSpotGate::default();

    gate.on_filtered_key_press(WIN, t0);
    gate.on_filtered_key_press(WIN, t0 + Duration::from_millis(2));
    gate.queue_spot(WIN, 25, 40);

    let t1 = t0 + Duration::from_millis(5);
    assert!(!gate.has_ready_spot(t1, |_| true));
    assert!(drain_all(&mut gate, t1).is_empty());

    // KeyRelease replay does not satisfy a pending KeyPress.
    gate.on_drained_event(
        &XimDrainedEvent::ReplayedKey { window: WIN, keycode: 38, pressed: false, state: 0, time: 0 },
        true,
        t1,
    );
    assert!(!gate.has_ready_spot(t1, |_| true));

    // First KeyPress replay leaves the second still in flight.
    gate.on_drained_event(
        &XimDrainedEvent::ReplayedKey { window: WIN, keycode: 38, pressed: true, state: 0, time: 0 },
        true,
        t1,
    );
    assert!(!gate.has_ready_spot(t1, |_| true));

    // Second KeyPress replay returns to Idle and flushes immediately.
    gate.on_drained_event(
        &XimDrainedEvent::ReplayedKey { window: WIN, keycode: 39, pressed: true, state: 0, time: 0 },
        true,
        t1,
    );
    assert!(gate.has_ready_spot(t1, |_| true));
    assert_eq!(drain_all(&mut gate, t1), vec![(WIN, 25, 40)]);
}

#[test]
fn defers_spot_across_slow_first_word_and_cangjie_composition_until_end() {
    let t0 = rune_core::time::now();
    let mut gate = ImeSpotGate::default();

    // Initial caret position before typing goes through right away.
    gate.queue_spot(WIN, 100, 50);
    assert_eq!(drain_all(&mut gate, t0), vec![(WIN, 100, 50)]);

    // User presses `b`; IM server takes 69 ms while the field slides every 16 ms.
    gate.on_filtered_key_press(WIN, t0);
    for step in 1..=4 {
        let ts = t0 + Duration::from_millis(step * 16);
        gate.queue_spot(WIN, 100 + step as i16, 50);
        assert!(!gate.has_ready_spot(ts, |_| true));
        assert!(drain_all(&mut gate, ts).is_empty());
    }

    // `XIM_PREEDIT_START` and `XIM_PREEDIT_DRAW("月")` arrive at 69 ms.
    let t_start = t0 + Duration::from_millis(69);
    gate.on_drained_event(&XimDrainedEvent::Ime(WIN, ImeEvent::Start), true, t_start);
    gate.on_drained_event(
        &XimDrainedEvent::Ime(WIN, ImeEvent::Update("月".into(), 3)),
        true,
        t_start,
    );
    // While composing, no timer wakeups are requested and spot updates remain deferred even past
    // `SPOT_DEFER_TIMEOUT`.
    let t_late = t_start + SPOT_DEFER_TIMEOUT + Duration::from_millis(100);
    gate.queue_spot(WIN, 120, 50);
    assert_eq!(gate.next_timeout(t_late, |_| true), None);
    assert!(drain_all(&mut gate, t_late).is_empty());

    // User presses `g` -> `肚`, then `Space` -> `Commit("肚")` + `End`.
    gate.on_filtered_key_press(WIN, t_late);
    gate.on_drained_event(
        &XimDrainedEvent::Ime(WIN, ImeEvent::Update("肚".into(), 3)),
        true,
        t_late + Duration::from_millis(5),
    );
    gate.queue_spot(WIN, 130, 50);
    assert!(drain_all(&mut gate, t_late + Duration::from_millis(5)).is_empty());

    let t_commit = t_late + Duration::from_millis(20);
    gate.on_filtered_key_press(WIN, t_commit);
    gate.on_drained_event(
        &XimDrainedEvent::Ime(WIN, ImeEvent::Update(String::new(), 0)),
        true,
        t_commit + Duration::from_millis(1),
    );
    gate.on_drained_event(
        &XimDrainedEvent::Commit(WIN, "肚".into()),
        true,
        t_commit + Duration::from_millis(1),
    );
    // Still settling until `End` arrives.
    assert!(!gate.has_ready_spot(t_commit + Duration::from_millis(1), |_| true));

    gate.on_drained_event(
        &XimDrainedEvent::Ime(WIN, ImeEvent::End),
        true,
        t_commit + Duration::from_millis(2),
    );
    assert_eq!(drain_all(&mut gate, t_commit + Duration::from_millis(2)), vec![(WIN, 130, 50)]);
}

#[test]
fn defers_spot_between_hangul_commit_and_next_preedit_draw_without_restart() {
    let t0 = rune_core::time::now();
    let mut gate = ImeSpotGate::default();

    gate.on_filtered_key_press(WIN, t0);
    gate.on_ime_event(WIN, &ImeEvent::Start, true, t0);
    gate.on_ime_event(WIN, &ImeEvent::Update("간".into(), 3), true, t0);

    // Pressing the next vowel commits `가` and then draws `나` without `End` or a fresh `Start`.
    let t1 = t0 + Duration::from_millis(10);
    gate.on_filtered_key_press(WIN, t1);
    gate.on_drained_event(&XimDrainedEvent::Commit(WIN, "가".into()), true, t1);
    gate.queue_spot(WIN, 140, 50);
    assert!(!gate.has_ready_spot(t1, |_| true));
    assert_eq!(gate.next_timeout(t1, |_| true), Some(SPOT_DEFER_TIMEOUT));

    let t2 = t1 + Duration::from_millis(2);
    gate.on_ime_event(WIN, &ImeEvent::Update("나".into(), 3), true, t2);
    assert_eq!(gate.next_timeout(t2, |_| true), None);
    assert!(drain_all(&mut gate, t2 + SPOT_DEFER_TIMEOUT).is_empty());

    // Finishing the composition flushes the latest queued spot.
    let t3 = t2 + SPOT_DEFER_TIMEOUT + Duration::from_millis(5);
    gate.on_ime_event(WIN, &ImeEvent::End, true, t3);
    assert_eq!(drain_all(&mut gate, t3), vec![(WIN, 140, 50)]);
}

#[test]
fn keeps_spot_deferred_when_next_key_is_forwarded_before_commit_and_end() {
    let t0 = rune_core::time::now();
    let mut gate = ImeSpotGate::default();

    gate.on_ime_event(WIN, &ImeEvent::Start, true, t0);
    gate.on_ime_event(WIN, &ImeEvent::Update("肚".into(), 3), true, t0);

    // `Space` commits the first word, and `c` is forwarded before `Space`'s reply comes back.
    gate.on_filtered_key_press(WIN, t0 + Duration::from_millis(1));
    gate.on_filtered_key_press(WIN, t0 + Duration::from_millis(2));
    gate.queue_spot(WIN, 150, 50);

    let t_reply = t0 + Duration::from_millis(3);
    gate.on_ime_event(WIN, &ImeEvent::Update(String::new(), 0), true, t_reply);
    gate.on_drained_event(&XimDrainedEvent::Commit(WIN, "肚".into()), true, t_reply);
    gate.on_ime_event(WIN, &ImeEvent::End, true, t_reply);

    assert!(!gate.has_ready_spot(t_reply, |_| true));
    assert!(drain_all(&mut gate, t_reply).is_empty());

    // Once `c` is replayed (or starts composing), the gate settles cleanly.
    gate.on_drained_event(
        &XimDrainedEvent::ReplayedKey { window: WIN, keycode: 54, pressed: true, state: 0, time: 0 },
        true,
        t_reply + Duration::from_millis(1),
    );
    assert_eq!(drain_all(&mut gate, t_reply + Duration::from_millis(1)), vec![(WIN, 150, 50)]);
}

#[test]
fn pre_flush_drain_starting_composition_holds_back_ready_spot() {
    let t0 = rune_core::time::now();
    let mut gate = ImeSpotGate::default();

    gate.queue_spot(WIN, 80, 30);
    assert!(gate.has_ready_spot(t0, |_| true));

    // Simulates `collect_xim_queue()` discovering an already-arrived `XIM_PREEDIT_START` right
    // before `drain_ready_spots` calls `XSetICValues`.
    gate.on_drained_event(&XimDrainedEvent::Ime(WIN, ImeEvent::Start), true, t0);
    assert!(drain_all(&mut gate, t0).is_empty());
    assert!(gate.has_pending_spots());
}

#[test]
fn expires_silently_swallowed_key_and_commit_without_end() {
    let t0 = rune_core::time::now();
    let mut gate = ImeSpotGate::default();

    // Silently swallowed key (e.g. Shift toggle) without a queued spot causes no wakeup.
    gate.on_filtered_key_press(WIN, t0);
    assert_eq!(gate.next_timeout(t0, |_| true), None);

    // After expiry, a new filtered key does not inherit the stale pending count.
    let t1 = t0 + SPOT_DEFER_TIMEOUT + Duration::from_millis(1);
    gate.on_filtered_key_press(WIN, t1);
    gate.queue_spot(WIN, 12, 34);
    gate.on_drained_event(
        &XimDrainedEvent::ReplayedKey { window: WIN, keycode: 38, pressed: true, state: 0, time: 0 },
        true,
        t1 + Duration::from_millis(1),
    );
    assert_eq!(drain_all(&mut gate, t1 + Duration::from_millis(1)), vec![(WIN, 12, 34)]);

    // Commit without a trailing End expires after `SPOT_DEFER_TIMEOUT` and flushes.
    let t2 = t1 + Duration::from_millis(10);
    gate.on_ime_event(WIN, &ImeEvent::Start, true, t2);
    gate.on_drained_event(&XimDrainedEvent::Commit(WIN, "日".into()), true, t2);
    gate.queue_spot(WIN, 56, 78);
    assert_eq!(gate.next_timeout(t2, |_| true), Some(SPOT_DEFER_TIMEOUT));
    assert!(drain_all(&mut gate, t2 + SPOT_DEFER_TIMEOUT - Duration::from_millis(1)).is_empty());
    assert_eq!(drain_all(&mut gate, t2 + SPOT_DEFER_TIMEOUT), vec![(WIN, 56, 78)]);
}

#[test]
fn disabled_unfocused_inactive_and_destroyed_windows_reset_cleanly() {
    let t0 = rune_core::time::now();
    let mut gate = ImeSpotGate::default();

    // Spot queued while IME is disallowed stays pending without waking `poll()`, then flushes on
    // `on_enabled`.
    gate.queue_spot(WIN, 20, 30);
    assert!(!gate.has_ready_spot(t0, |_| false));
    assert_eq!(gate.next_timeout(t0, |_| false), None);
    assert!(!gate.drain_ready_spots(t0, |_, _, _| false));
    gate.on_enabled(WIN);
    assert_eq!(drain_all(&mut gate, t0), vec![(WIN, 20, 30)]);

    // Inactive `Start` / `Update` never lock the window into `Composing`.
    gate.on_ime_event(WIN, &ImeEvent::Start, false, t0);
    gate.on_ime_event(WIN, &ImeEvent::Update("明".into(), 3), false, t0);
    gate.queue_spot(WIN, 21, 30);
    assert_eq!(drain_all(&mut gate, t0), vec![(WIN, 21, 30)]);

    // `on_disabled` drops stale deferred spots and resets `last_sent` so re-enabling re-sends.
    gate.on_ime_event(WIN, &ImeEvent::Start, true, t0);
    gate.queue_spot(WIN, 99, 30);
    gate.on_disabled(WIN);
    assert!(!gate.has_pending_spots());
    gate.on_enabled(WIN);
    gate.queue_spot(WIN, 21, 30);
    assert_eq!(drain_all(&mut gate, t0), vec![(WIN, 21, 30)]);

    // `on_unfocused` drops deferred spot and clears composition state.
    gate.on_ime_event(WIN, &ImeEvent::Start, true, t0);
    gate.queue_spot(WIN, 44, 55);
    gate.on_unfocused(WIN);
    assert!(!gate.has_pending_spots());
    gate.queue_spot(WIN, 45, 55);
    assert_eq!(drain_all(&mut gate, t0), vec![(WIN, 45, 55)]);

    // `remove_window` forgets the window entirely.
    gate.queue_spot(WIN, 60, 70);
    gate.remove_window(WIN);
    assert!(!gate.has_pending_spots());
}
