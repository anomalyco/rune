//! Deterministic unit tests for `Tx::announce` priority and bounded per-politeness queuing.

use std::time::Duration;

use rune_a11y::{Live, TreeUpdate};

use super::throttle::State as ThrottleState;
use super::tree::ANNOUNCER;
use super::{AccessibilityLink, Announcement, MAX_QUEUED_PER_LANE};
use crate::{Cx, El, Env, LiveRegion, Runtime, ScrollSpec, TouchPhase, Tx, col, el, text};

fn announcer_of(update: &TreeUpdate) -> Option<(String, Live)> {
    let (_, node) = update.nodes.iter().find(|(id, _)| *id == ANNOUNCER)?;
    let label = node.label()?.to_owned();
    let live = node.live()?;
    Some((label, live))
}

fn strip_zwsp(s: &str) -> &str {
    s.trim_end_matches('\u{200B}')
}

fn plain_runtime() -> Runtime<()> {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| col().size(200.0, 100.0).child(text("Body").key("body")),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

fn active_runtime() -> Runtime<()> {
    let mut rt = plain_runtime();
    rt.a11y_activate("App");
    assert!(rt.a11y_update().is_some(), "initial full tree");
    rt
}

#[test]
fn sizes_stay_within_budget() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn tx_announce_skips_off_and_blank_without_boxing_cold() {
    let mut tx = Tx::default();
    tx.announce("Ignored off", LiveRegion::Off);
    tx.announce("", LiveRegion::Assertive);
    tx.announce("   \t\n ", LiveRegion::Polite);
    assert!(tx.cold().is_none(), "ignored announcements must not allocate TxCold");

    tx.announce("Disk full", LiveRegion::Assertive);
    tx.announce("Draft saved", LiveRegion::Polite);
    let queued = tx.take_cold(|cold| &mut cold.announcements);
    assert_eq!(
        queued,
        vec![
            ("Disk full".to_owned(), LiveRegion::Assertive),
            ("Draft saved".to_owned(), LiveRegion::Polite),
        ]
    );
}

#[test]
fn tx_cold_merge_preserves_order_and_priority_candidates() {
    let mut first = Tx::default();
    first.announce("Auth expired", LiveRegion::Assertive);
    let mut second = Tx::default();
    second.announce("Synced 3 notes", LiveRegion::Polite);
    second.announce("Connection restored", LiveRegion::Assertive);

    let mut cold_first = first.take_cold(|cold| cold);
    let cold_second = second.take_cold(|cold| cold);
    cold_first.merge(cold_second);
    assert_eq!(
        cold_first.announcements,
        vec![
            ("Auth expired".to_owned(), LiveRegion::Assertive),
            ("Synced 3 notes".to_owned(), LiveRegion::Polite),
            ("Connection restored".to_owned(), LiveRegion::Assertive),
        ]
    );
}

#[test]
fn announcement_state_machine_orders_assertive_before_polite_and_bounds_lanes() {
    let mut ann = Announcement::default();
    ann.say("p1".into(), LiveRegion::Polite, true);
    ann.say("a1".into(), LiveRegion::Assertive, true);
    ann.say("p2".into(), LiveRegion::Polite, true);
    ann.say("a2".into(), LiveRegion::Assertive, true);
    ann.say("   ".into(), LiveRegion::Assertive, true);
    ann.say("off".into(), LiveRegion::Off, true);

    // Preempting undelivered Polite with Assertive must not double-bump `said`.
    assert_eq!(ann.said(), 1);
    let mut cursor = 0;
    let drained = ann.drain_pending_for_cursor(&mut cursor);
    let pairs: Vec<(&str, LiveRegion)> = drained.iter().map(|(s, h)| (strip_zwsp(s), *h)).collect();
    assert_eq!(
        pairs,
        vec![
            ("a1", LiveRegion::Assertive),
            ("a2", LiveRegion::Assertive),
            ("p1", LiveRegion::Polite),
            ("p2", LiveRegion::Polite),
        ]
    );
    assert_eq!(cursor, ann.said());
    assert!(ann.drain_pending_for_cursor(&mut cursor).is_empty());

    // Polite burst never evicts active Assertive and drops only oldest polite overflow.
    ann.say("critical".into(), LiveRegion::Assertive, true);
    for i in 0..(MAX_QUEUED_PER_LANE + 4) {
        ann.say(format!("polite-{i}"), LiveRegion::Polite, true);
    }
    let burst = ann.drain_pending_for_cursor(&mut cursor);
    assert_eq!(burst.len(), 1 + MAX_QUEUED_PER_LANE);
    assert_eq!((strip_zwsp(&burst[0].0), burst[0].1), ("critical", LiveRegion::Assertive));
    assert_eq!(
        (strip_zwsp(&burst[1].0), burst[1].1),
        ("polite-4", LiveRegion::Polite)
    );
    let last_idx = MAX_QUEUED_PER_LANE + 3;
    assert_eq!(
        (strip_zwsp(&burst.last().unwrap().0), burst.last().unwrap().1),
        (format!("polite-{last_idx}").as_str(), LiveRegion::Polite)
    );
}

#[test]
fn polite_preemption_when_lane_full_keeps_newest_polite_items() {
    let mut ann = Announcement::default();
    ann.say("p0".into(), LiveRegion::Polite, true);
    for i in 1..=MAX_QUEUED_PER_LANE {
        ann.say(format!("p{i}"), LiveRegion::Polite, true);
    }
    ann.say("urgent".into(), LiveRegion::Assertive, true);

    let mut cursor = 0;
    let drained = ann.drain_pending_for_cursor(&mut cursor);
    assert_eq!(drained.len(), 1 + MAX_QUEUED_PER_LANE);
    assert_eq!((strip_zwsp(&drained[0].0), drained[0].1), ("urgent", LiveRegion::Assertive));
    assert_eq!((strip_zwsp(&drained[1].0), drained[1].1), ("p1", LiveRegion::Polite));
    assert_eq!(
        strip_zwsp(&drained.last().unwrap().0),
        format!("p{MAX_QUEUED_PER_LANE}")
    );
}

#[test]
fn repeated_assertive_after_preempted_polite_still_flips_zwsp_parity() {
    let mut ann = Announcement::default();
    ann.say("Failed".into(), LiveRegion::Assertive, true);
    let first = ann.words().expect("first assertive");
    ann.mark_delivered();

    // Next cycle: Polite queued first, then identical Assertive preempts it before delivery.
    ann.say("Background sync".into(), LiveRegion::Polite, true);
    ann.say("Failed".into(), LiveRegion::Assertive, true);
    let second = ann.words().expect("second assertive");
    assert_eq!(second.1, LiveRegion::Assertive);
    assert_eq!(strip_zwsp(&second.0), "Failed");
    assert_ne!(
        first.0, second.0,
        "identical repeated assertive label must toggle \\u{{200B}} even after preempting polite"
    );
}

#[test]
fn late_polite_cannot_jump_ahead_of_queued_assertive_after_partial_drain() {
    let mut ann = Announcement::default();
    ann.say("a1".into(), LiveRegion::Assertive, true);
    ann.say("a2".into(), LiveRegion::Assertive, true);
    assert_eq!(ann.words().map(|(s, h)| (strip_zwsp(&s).to_owned(), h)), Some(("a1".into(), LiveRegion::Assertive)));
    ann.mark_delivered();

    // Another handler emits Polite before `a2` is flushed.
    ann.say("p1".into(), LiveRegion::Polite, true);
    assert!(ann.advance_if_delivered());
    assert_eq!(ann.words().map(|(s, h)| (strip_zwsp(&s).to_owned(), h)), Some(("a2".into(), LiveRegion::Assertive)));
    ann.mark_delivered();

    assert!(ann.advance_if_delivered());
    assert_eq!(ann.words().map(|(s, h)| (strip_zwsp(&s).to_owned(), h)), Some(("p1".into(), LiveRegion::Polite)));
    ann.mark_delivered();

    assert!(!ann.advance_if_delivered());
}

#[test]
fn runtime_same_frame_assertive_then_polite_never_downgrades() {
    let mut rt = active_runtime();
    assert!(!rt.update_if(|_, tx| {
        tx.announce("Save failed", LiveRegion::Assertive);
        tx.announce("Draft synced", LiveRegion::Polite);
        false
    }));
    rt.frame(1.0 / 60.0);

    // Snapshot immediately after the frame must show the Assertive alert, never Polite.
    let snap = announcer_of(&rt.accessibility_tree()).expect("announcer in snapshot");
    assert_eq!((strip_zwsp(&snap.0), snap.1), ("Save failed", Live::Assertive));

    // First update flushes Assertive and schedules a wake for the queued Polite message.
    let u1 = rt.a11y_update().expect("first update must emit Assertive");
    let a1 = announcer_of(&u1).expect("announcer in u1");
    assert_eq!((strip_zwsp(&a1.0), a1.1), ("Save failed", Live::Assertive));
    assert!(
        rt.core().wake_deadline().is_some(),
        "queued follow-up announcement must schedule a wake"
    );

    // Second update flushes the deferred Polite message.
    let u2 = rt.a11y_update().expect("second update must emit deferred Polite");
    let a2 = announcer_of(&u2).expect("announcer in u2");
    assert_eq!((strip_zwsp(&a2.0), a2.1), ("Draft synced", Live::Polite));

    // Queue is now empty: no extra update.
    assert!(rt.a11y_update().is_none());

    // A later frame's Polite announcement is delivered normally once Assertive drained.
    assert!(!rt.update_if(|_, tx| {
        tx.announce("All caught up", LiveRegion::Polite);
        false
    }));
    rt.frame(1.0 / 60.0);
    let u3 = rt.a11y_update().expect("next frame Polite update");
    let a3 = announcer_of(&u3).expect("announcer in u3");
    assert_eq!((strip_zwsp(&a3.0), a3.1), ("All caught up", Live::Polite));
    assert!(rt.a11y_update().is_none());
}

#[test]
fn runtime_same_frame_polite_then_assertive_promotes_assertive_first() {
    let mut rt = active_runtime();
    assert!(!rt.update_if(|_, tx| {
        tx.announce("Background indexing", LiveRegion::Polite);
        tx.announce("Permission denied", LiveRegion::Assertive);
        false
    }));
    rt.frame(1.0 / 60.0);

    let snap = announcer_of(&rt.accessibility_tree()).expect("announcer in snapshot");
    assert_eq!((strip_zwsp(&snap.0), snap.1), ("Permission denied", Live::Assertive));

    let u1 = rt.a11y_update().expect("Assertive delivered first");
    let a1 = announcer_of(&u1).expect("announcer in u1");
    assert_eq!((strip_zwsp(&a1.0), a1.1), ("Permission denied", Live::Assertive));

    let u2 = rt.a11y_update().expect("displaced Polite delivered second");
    let a2 = announcer_of(&u2).expect("announcer in u2");
    assert_eq!((strip_zwsp(&a2.0), a2.1), ("Background indexing", Live::Polite));

    assert!(rt.a11y_update().is_none());
}

#[test]
fn runtime_multiple_handlers_and_repeated_same_frame_announcements() {
    #[derive(Default)]
    struct App {
        poll_announce: bool,
    }
    let mut rt = Runtime::new(
        App::default(),
        |_: &App, _: &mut Cx<App>| {
            col()
                .size(200.0, 100.0)
                .child(
                    el().key("btn")
                        .role("button")
                        .label("Go")
                        .size(100.0, 40.0)
                        .on_press(|s: &mut App, tx: &mut Tx| {
                            s.poll_announce = true;
                            tx.request_poll();
                            tx.announce("Error one", LiveRegion::Assertive);
                            tx.announce("Status one", LiveRegion::Polite);
                        }),
                )
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, _, tx| {
        if s.poll_announce {
            s.poll_announce = false;
            tx.announce("Status two", LiveRegion::Polite);
            tx.announce("Error one", LiveRegion::Assertive);
        }
        false
    });
    rt.frame(0.0);
    rt.a11y_activate("App");
    assert!(rt.a11y_update().is_some());

    // Also emit a pre-frame update before the press + poll run in the same frame.
    assert!(!rt.update_if(|_, tx| {
        tx.announce("Pre-frame status", LiveRegion::Polite);
        false
    }));
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(1.0 / 60.0);

    let mut raw_labels = Vec::new();
    let mut seen = Vec::new();
    while let Some(u) = rt.a11y_update() {
        let (label, live) = announcer_of(&u).expect("announcer in update");
        raw_labels.push(label.clone());
        seen.push((strip_zwsp(&label).to_owned(), live));
    }

    assert_eq!(
        seen,
        vec![
            ("Error one".to_owned(), Live::Assertive),
            ("Error one".to_owned(), Live::Assertive),
            ("Pre-frame status".to_owned(), Live::Polite),
            ("Status one".to_owned(), Live::Polite),
            ("Status two".to_owned(), Live::Polite),
        ]
    );
    assert_ne!(
        raw_labels[0], raw_labels[1],
        "consecutive identical announcements must alternate \\u{{200B}} suffix"
    );
}

#[test]
fn runtime_without_a11y_active_preserves_same_frame_priority_and_updates_next_frame() {
    let mut rt = plain_runtime();

    // Same frame without activation: Assertive followed by Polite keeps Assertive.
    assert!(!rt.update_if(|_, tx| {
        tx.announce("Disk full", LiveRegion::Assertive);
        false
    }));
    assert!(!rt.update_if(|_, tx| {
        tx.announce("Status updated", LiveRegion::Polite);
        false
    }));
    rt.frame(1.0 / 60.0);
    let snap1 = announcer_of(&rt.accessibility_tree()).expect("frame 1 announcer");
    assert_eq!((strip_zwsp(&snap1.0), snap1.1), ("Disk full", Live::Assertive));

    // An idle follow-up frame retains the last announcement.
    rt.frame(1.0 / 60.0);
    let snap_idle = announcer_of(&rt.accessibility_tree()).expect("idle frame announcer");
    assert_eq!((strip_zwsp(&snap_idle.0), snap_idle.1), ("Disk full", Live::Assertive));

    // A later frame's Polite announcement replaces the prior sealed frame's Assertive.
    assert!(!rt.update_if(|_, tx| {
        tx.announce("Saved cleanly", LiveRegion::Polite);
        false
    }));
    rt.frame(1.0 / 60.0);
    let snap2 = announcer_of(&rt.accessibility_tree()).expect("frame 3 announcer");
    assert_eq!((strip_zwsp(&snap2.0), snap2.1), ("Saved cleanly", Live::Polite));
}

#[test]
fn active_scroll_pacing_flushes_queued_follow_up_announcement_immediately() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let mut list = col().w(300.0);
            for i in 0..20 {
                list = list.child(el().key(format!("r-{i}")).size(280.0, 50.0));
            }
            col().size(300.0, 200.0).child(
                col().key("scroller")
                    .size(300.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(list),
            )
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = ThrottleState::default();
    let t0 = crate::time::now();
    link.activate();
    assert!(!link.receive_core(rt.core_mut(), "Scroll"));
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_some());

    // Enter active touch scroll (matches a11y::perf_tests setup).
    rt.touch(1, TouchPhase::Started, 150.0, 160.0, 0.0);
    rt.frame(1.0 / 60.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 110.0, 0.016);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_scroll_active());
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0)
            .is_none(),
        "entering active scroll defers geometry-only sync without Frame-0 stall"
    );
    assert_eq!(
        throttle,
        ThrottleState::Defer {
            cap_due: t0 + super::throttle::MOTION_MAX_DEFER,
            settle_due: t0 + super::throttle::GEOMETRY_SETTLE_DEBOUNCE,
        }
    );

    // Queue Assertive + Polite in one frame during active scroll deferral.
    assert!(!rt.update_if(|_, tx| {
        tx.announce("Network lost", LiveRegion::Assertive);
        tx.announce("Retrying", LiveRegion::Polite);
        false
    }));
    rt.frame(1.0 / 60.0);

    let u1 = link
        .update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(24))
        .expect("Assertive flushes immediately during active scroll");
    assert_eq!(
        announcer_of(&u1).map(|(s, h)| (strip_zwsp(&s).to_owned(), h)),
        Some(("Network lost".to_owned(), Live::Assertive))
    );

    let u2 = link
        .update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(32))
        .expect("queued Polite follow-up stays urgent during active scroll");
    assert_eq!(
        announcer_of(&u2).map(|(s, h)| (strip_zwsp(&s).to_owned(), h)),
        Some(("Retrying".to_owned(), Live::Polite))
    );
}

#[test]
fn runtime_window_title_lifecycle_and_panic_rollback() {
    // 1. Standalone Runtime::new starts with no title (before and after frame) until Tx::set_title latches.
    let mut standalone = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| col().size(200.0, 100.0).child(text("Body").key("body")),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    assert_eq!(standalone.window_title(), None);
    standalone.frame(0.0);
    assert_eq!(standalone.window_title(), None);
    assert!(!standalone.update_if(|_, tx| {
        tx.set_title("Standalone");
        false
    }));
    assert_eq!(standalone.window_title(), Some("Standalone"));
    standalone.frame(1.0 / 60.0);
    assert_eq!(standalone.window_title(), Some("Standalone"));

    // 2. App::headless_runtime seeds window_title from AppSpec::title, updates immediately on
    //    Tx::set_title, persists across frames, and never latches partial titles from panicking
    //    handlers under recover_panics(true).
    let spec = crate::AppSpec::new(
        "Draft",
        (240.0, 120.0),
        || (),
        |_: &(), _: &mut Cx<()>| {
            col().size(240.0, 120.0).child(
                el().key("panic-btn")
                    .size(100.0, 40.0)
                    .on_press(|_: &mut (), tx: &mut Tx| {
                        tx.set_title("Partial Panic Title");
                        tx.announce("Partial Panic Alert", LiveRegion::Assertive);
                        panic!("handler boom");
                    }),
            )
        },
    );
    let mut rt = crate::App::new(spec)
        .recover_panics(true)
        .headless_runtime((240.0, 120.0), Env::default());
    assert_eq!(rt.window_title(), Some("Draft"));
    rt.frame(0.0);
    assert_eq!(rt.window_title(), Some("Draft"));

    assert!(!rt.update_if(|_, tx| {
        tx.set_title("Draft — Edited");
        false
    }));
    assert_eq!(
        rt.window_title(),
        Some("Draft — Edited"),
        "Tx::set_title must be visible on Runtime::window_title immediately on latch"
    );
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.window_title(), Some("Draft — Edited"));

    // Panicking pointer handler must not latch partial title or announcements.
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.panic_report().is_some(), "panic caught by recover_panics");
    assert_eq!(
        rt.window_title(),
        Some("Draft — Edited"),
        "panicking handler must not latch partial Tx::set_title"
    );
    assert!(
        rt.take_announcements().is_empty(),
        "panicking handler must not latch partial Tx::announce"
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.window_title(), Some("Draft — Edited"));

    // Panicking update closure after recovery also rolls back partial Tx::set_title.
    rt.recover_panic();
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| {
        tx.set_title("Dropped Update Title");
        panic!("update boom");
    });
    assert!(rt.panic_report().is_some());
    assert_eq!(rt.window_title(), Some("Draft — Edited"));
}

#[test]
fn runtime_take_announcements_orders_cleans_and_drains() {
    let mut rt = plain_runtime();
    assert!(rt.take_announcements().is_empty());

    // Blank strings and LiveRegion::Off are ignored.
    assert!(!rt.update_if(|_, tx| {
        tx.announce("Ignored off", LiveRegion::Off);
        tx.announce("", LiveRegion::Assertive);
        tx.announce("   \t\n ", LiveRegion::Polite);
        false
    }));
    assert!(rt.take_announcements().is_empty());

    // Assertive strictly precedes Polite with FIFO order preserved within each lane.
    assert!(!rt.update_if(|_, tx| {
        tx.announce("p1", LiveRegion::Polite);
        tx.announce("a1", LiveRegion::Assertive);
        tx.announce("p2", LiveRegion::Polite);
        tx.announce("a2", LiveRegion::Assertive);
        false
    }));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.take_announcements(),
        vec![
            ("a1".to_owned(), LiveRegion::Assertive),
            ("a2".to_owned(), LiveRegion::Assertive),
            ("p1".to_owned(), LiveRegion::Polite),
            ("p2".to_owned(), LiveRegion::Polite),
        ]
    );
    assert!(
        rt.take_announcements().is_empty(),
        "immediate second drain must return empty Vec"
    );

    // Identical repeats across parities and within a single batch never include `\u{200B}`.
    for _ in 0..4 {
        assert!(!rt.update_if(|_, tx| {
            tx.announce("Saved", LiveRegion::Polite);
            false
        }));
        let drained = rt.take_announcements();
        assert_eq!(drained, vec![("Saved".to_owned(), LiveRegion::Polite)]);
        assert!(!drained[0].0.contains('\u{200B}'));
    }
    assert!(!rt.update_if(|_, tx| {
        tx.announce("Alert", LiveRegion::Assertive);
        tx.announce("Alert", LiveRegion::Assertive);
        false
    }));
    let repeated = rt.take_announcements();
    assert_eq!(
        repeated,
        vec![
            ("Alert".to_owned(), LiveRegion::Assertive),
            ("Alert".to_owned(), LiveRegion::Assertive),
        ]
    );
    assert!(repeated.iter().all(|(msg, _)| !msg.contains('\u{200B}')));
    assert!(rt.take_announcements().is_empty());

    // After AccessKit delivers the active slot, take_announcements drains only remaining queued items.
    let mut active = active_runtime();
    assert!(!active.update_if(|_, tx| {
        tx.announce("Active delivered", LiveRegion::Assertive);
        tx.announce("Queued follow-up", LiveRegion::Polite);
        false
    }));
    active.frame(1.0 / 60.0);
    assert!(active.a11y_update().is_some(), "delivers active slot");
    assert_eq!(
        active.take_announcements(),
        vec![("Queued follow-up".to_owned(), LiveRegion::Polite)]
    );
    assert!(active.take_announcements().is_empty());
}
