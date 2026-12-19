use std::time::Duration;

use super::{Effect, Event, GEOMETRY_SETTLE_DEBOUNCE, MOTION_MAX_DEFER, SYNC_INTERVAL, State, is_defer_deadline, step};
use crate::a11y::AccessibilityLink;
use crate::a11y::tests_support::ak_node;
use crate::{Cx, El, Env, LiveRegion, Runtime, Tx, col, el, text};

#[test]
fn poll_commit_pacing_coalesces_within_80ms_and_flushes_on_deadline_or_urgent() {
    let t0 = crate::time::now();
    let mut state = State::default();

    // First background poll commit syncs immediately (0 ms) and enters CommitCooldown with no
    // background timer armed (zero wakes for an isolated commit).
    let fx: Vec<_> = step(
        &mut state,
        Event::PollCommit {
            now: t0,
            urgent: false,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::CommitCooldown { last_sync: t0 });
    assert_eq!(state.deadline(), None);

    // Unchanged follow-up turns (e.g. frame_presented or pointer move) inside CommitCooldown
    // MUST stay in CommitCooldown with deadline() == None (no spurious 80 ms wake timer).
    let t_idle = t0 + Duration::from_millis(8);
    assert!(
        step(&mut state, Event::Turn { now: t_idle, motion: false, streaming: false, urgent: false, geometry_only_dirty: false })
        .is_empty()
    );
    assert_eq!(state, State::CommitCooldown { last_sync: t0 });
    assert_eq!(state.deadline(), None);

    // Consecutive non-urgent poll commits within 80 ms coalesce into HoldingCommit with deadline.
    let t1 = t0 + Duration::from_millis(16);
    assert!(
        step(
            &mut state,
            Event::PollCommit {
                now: t1,
                urgent: false
            }
        )
        .is_empty()
    );
    assert_eq!(
        state,
        State::HoldingCommit {
            due: t0 + SYNC_INTERVAL
        }
    );
    assert_eq!(state.deadline(), Some(t0 + SYNC_INTERVAL));

    let t2 = t0 + Duration::from_millis(32);
    assert!(
        step(
            &mut state,
            Event::PollCommit {
                now: t2,
                urgent: false
            }
        )
        .is_empty()
    );
    assert_eq!(state.deadline(), Some(t0 + SYNC_INTERVAL));

    // Unrelated non-urgent turn (e.g. spinner/animation frame without motion/streaming) inside
    // 80 ms does not bypass HoldingCommit.
    let t3 = t0 + Duration::from_millis(48);
    assert!(
        step(&mut state, Event::Turn { now: t3, motion: false, streaming: false, urgent: false, geometry_only_dirty: false })
        .is_empty()
    );
    assert_eq!(
        state,
        State::HoldingCommit {
            due: t0 + SYNC_INTERVAL
        }
    );

    // Deadline wake after commits stop flushes trailing state and returns cleanly to Rest.
    let due = t0 + SYNC_INTERVAL;
    let fx: Vec<_> = step(&mut state, Event::Turn { now: due, motion: false, streaming: false, urgent: false, geometry_only_dirty: false })
    .into_iter()
    .collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Rest);
    assert_eq!(state.deadline(), None);

    // Urgent poll commit inside HoldingCommit flushes immediately (0 ms) and clears deadline.
    assert_eq!(
        step(
            &mut state,
            Event::PollCommit {
                now: due,
                urgent: false
            }
        )
        .into_iter()
        .collect::<Vec<_>>(),
        [Effect::SyncNow]
    );
    assert!(
        step(
            &mut state,
            Event::PollCommit {
                now: due + Duration::from_millis(12),
                urgent: false
            }
        )
        .is_empty()
    );
    assert_eq!(state.deadline(), Some(due + SYNC_INTERVAL));

    let t_urgent = due + Duration::from_millis(20);
    let fx: Vec<_> = step(
        &mut state,
        Event::PollCommit {
            now: t_urgent,
            urgent: true,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(
        state,
        State::CommitCooldown {
            last_sync: t_urgent
        }
    );
    assert_eq!(state.deadline(), None);

    // Urgent non-poll turn (user input, focus, announcement, modal) inside HoldingCommit also
    // flushes immediately (0 ms) and returns to Rest.
    assert!(
        step(
            &mut state,
            Event::PollCommit {
                now: t_urgent + Duration::from_millis(10),
                urgent: false
            },
        )
        .is_empty()
    );
    assert!(state.deadline().is_some());
    let fx: Vec<_> = step(&mut state, Event::Turn { now: t_urgent + Duration::from_millis(16), motion: false, streaming: false, urgent: true, geometry_only_dirty: false })
    .into_iter()
    .collect();
    assert_eq!(fx, [Effect::SyncNow]);
    assert_eq!(state, State::Rest);
    assert_eq!(state.deadline(), None);
}

#[test]
fn paced_link_coalesces_back_to_back_poll_commits_without_reveal_and_flushes_urgent_immediately() {
    #[derive(Default)]
    struct PollStreamApp {
        pending_chunk: Option<&'static str>,
        pending_focus: Option<&'static str>,
        pending_announce: Option<&'static str>,
        pending_modal: Option<bool>,
        log: String,
        clicks: u32,
        modal_open: bool,
    }

    fn view(s: &PollStreamApp, _: &mut Cx<PollStreamApp>) -> El {
        let mut root = col()
            .key("root")
            .size(320.0, 240.0)
            .child(text(s.log.clone()).key("log").w_full().h(40.0))
            .child(
                el().key("btn")
                    .role("button")
                    .label(format!("Clicks {}", s.clicks))
                    .size(120.0, 32.0)
                    .focusable(true)
                    .on_press(|s: &mut PollStreamApp| s.clicks += 1),
            )
            .child(
                el().key("other")
                    .role("button")
                    .label("Other")
                    .size(120.0, 32.0)
                    .focusable(true)
                    .on_press(|_: &mut PollStreamApp| {}),
            );
        if s.modal_open {
            root = root.child(
                el().key("dialog")
                    .role("dialog")
                    .label("Alert")
                    .size(200.0, 100.0)
                    .transition(crate::Transition::none())
                    .modal(true, |s: &mut PollStreamApp| s.modal_open = false),
            );
        }
        root
    }

    fn poll(s: &mut PollStreamApp, _now: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        if let Some(chunk) = s.pending_chunk.take() {
            s.log.push_str(chunk);
            changed = true;
        }
        if let Some(target) = s.pending_focus.take() {
            tx.focus(target, true);
            changed = true;
        }
        if let Some(msg) = s.pending_announce.take() {
            tx.announce(msg, LiveRegion::Polite);
            changed = true;
        }
        if let Some(open) = s.pending_modal.take() {
            s.modal_open = open;
            changed = true;
        }
        changed
    }

    let mut rt = Runtime::new(
        PollStreamApp {
            log: "init".to_owned(),
            ..Default::default()
        },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(poll);
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "PollStream");
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0)
            .is_some()
    );
    assert!(!rt.core().a11y_motion_active());
    assert!(!rt.core().a11y_streaming_active());

    // First background poll commit syncs immediately (0 ms) and enters CommitCooldown.
    rt.state.pending_chunk = Some(" a");
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().a11y_motion_active());
    assert!(!rt.core().a11y_streaming_active());
    let first = link
        .update_paced(rt.core_mut(), &mut throttle, t0)
        .expect("first poll commit flushes immediately");
    assert!(
        ak_node(&first, "log")
            .1
            .value()
            .unwrap_or("")
            .ends_with(" a")
    );
    assert_eq!(throttle, State::CommitCooldown { last_sync: t0 });
    assert_eq!(throttle.deadline(), None);

    // Follow-up non-urgent poll commits within 80 ms coalesce without building a tree update.
    rt.state.pending_chunk = Some(" b");
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(16))
            .is_none(),
        "second poll commit within 80 ms must coalesce"
    );
    assert_eq!(throttle.deadline(), Some(t0 + SYNC_INTERVAL));

    rt.state.pending_chunk = Some(" c");
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(32))
            .is_none(),
        "third poll commit within 80 ms must remain held"
    );
    assert_eq!(throttle.deadline(), Some(t0 + SYNC_INTERVAL));

    // When commits stop, reaching the 80 ms deadline flushes the coalesced text and clears
    // the timer deadline (zero idle wakes), returning to Rest once the cooldown elapses.
    let t_due = t0 + SYNC_INTERVAL;
    let settled = link
        .update_paced(rt.core_mut(), &mut throttle, t_due)
        .expect("deadline wake must flush trailing coalesced poll commit");
    assert!(
        ak_node(&settled, "log")
            .1
            .value()
            .unwrap_or("")
            .ends_with(" a b c")
    );
    assert_eq!(throttle, State::CommitCooldown { last_sync: t_due });
    assert_eq!(throttle.deadline(), None);

    let t_rest = t_due + SYNC_INTERVAL;
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_rest)
            .is_none()
    );
    assert_eq!(throttle, State::Rest);
    assert_eq!(throttle.deadline(), None);

    // Start another burst and verify urgent events bypass the 80 ms cooldown immediately (0 ms):
    // 1. Focus move during poll commit.
    rt.state.pending_chunk = Some(" d");
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_rest)
            .is_some()
    );
    rt.state.pending_chunk = Some(" e");
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(
            rt.core_mut(),
            &mut throttle,
            t_rest + Duration::from_millis(12)
        )
        .is_none()
    );
    rt.state.pending_chunk = Some(" f");
    rt.state.pending_focus = Some("other");
    rt.frame(1.0 / 60.0);
    let t_focus = t_rest + Duration::from_millis(20);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_focus)
            .is_some(),
        "focus change during poll commit must flush immediately"
    );
    assert_eq!(throttle.deadline(), None);

    // 2. Live-region announcement during poll commit.
    rt.state.pending_chunk = Some(" g");
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(
            rt.core_mut(),
            &mut throttle,
            t_focus + Duration::from_millis(10)
        )
        .is_none()
    );
    rt.state.pending_announce = Some("Ready");
    rt.frame(1.0 / 60.0);
    let t_ann = t_focus + Duration::from_millis(18);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_ann)
            .is_some(),
        "Tx::announce during poll commit must flush immediately"
    );
    assert_eq!(throttle.deadline(), None);

    // 3. Modal open during poll commit.
    rt.state.pending_chunk = Some(" h");
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(
            rt.core_mut(),
            &mut throttle,
            t_ann + Duration::from_millis(10)
        )
        .is_none()
    );
    rt.state.pending_modal = Some(true);
    rt.frame(1.0 / 60.0);
    let t_modal = t_ann + Duration::from_millis(18);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_modal)
            .is_some(),
        "modal open during poll commit must flush immediately"
    );
    assert_eq!(throttle.deadline(), None);

    // 4. User pointer input (CommitWhy::INPUT) inside HoldingCommit flushes immediately.
    rt.state.pending_modal = Some(false);
    rt.frame(1.0 / 60.0);
    let t_close = t_modal + Duration::from_millis(10);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_close)
            .is_some()
    );
    rt.state.pending_chunk = Some(" i");
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(
            rt.core_mut(),
            &mut throttle,
            t_close + Duration::from_millis(10)
        )
        .is_none()
    );
    let btn_rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("btn"))
        .expect("btn")
        .rect;
    let (bx, by) = (
        btn_rect[0] + btn_rect[2] * 0.5,
        btn_rect[1] + btn_rect[3] * 0.5,
    );
    rt.pointer_move(bx, by);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    let t_input = t_close + Duration::from_millis(20);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_input)
            .is_some(),
        "CommitWhy::INPUT must bypass poll-commit throttle immediately"
    );
    assert_eq!(throttle, State::Rest);
    assert_eq!(throttle.deadline(), None);
}

#[test]
fn poll_commits_flush_immediately_on_proxy_focus_a11y_modal_live_region_and_motion_settle() {
    use crate::ScrollSpec;
    use crate::TouchPhase;

    #[derive(Default)]
    struct UrgentPropsApp {
        pending_chunk: Option<&'static str>,
        pending_proxy_focus: Option<bool>,
        pending_a11y_modal: Option<bool>,
        pending_live: Option<&'static str>,
        log: String,
        proxy_focus_second: bool,
        a11y_modal_open: bool,
        live_status: String,
    }

    fn view(s: &UrgentPropsApp, _: &mut Cx<UrgentPropsApp>) -> El {
        let mut first = el()
            .key("pf-1")
            .role("button")
            .label("One")
            .size(100.0, 24.0);
        let mut second = el()
            .key("pf-2")
            .role("button")
            .label("Two")
            .size(100.0, 24.0);
        if s.proxy_focus_second {
            second = second.a11y_focused();
        } else {
            first = first.a11y_focused();
        }
        let mut scroller_list = col().w(280.0);
        for i in 0..20 {
            scroller_list = scroller_list.child(text(format!("Row {i}")).h(30.0));
        }
        let mut root = col()
            .key("root")
            .size(320.0, 240.0)
            .child(text(s.log.clone()).key("log").w_full().h(24.0))
            .child(
                text(s.live_status.clone())
                    .key("status")
                    .live_region(LiveRegion::Polite)
                    .w_full()
                    .h(24.0),
            )
            .child(first)
            .child(second)
            .child(
                col()
                    .key("scroller")
                    .size(280.0, 100.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(scroller_list),
            );
        if s.a11y_modal_open {
            root = root.child(
                el().key("proxy-modal")
                    .role("dialog")
                    .label("Proxy Modal")
                    .a11y_modal()
                    .transition(crate::Transition::none())
                    .size(200.0, 80.0),
            );
        }
        root
    }

    fn poll(s: &mut UrgentPropsApp, _now: f64, _tx: &mut Tx) -> bool {
        let mut changed = false;
        if let Some(chunk) = s.pending_chunk.take() {
            s.log.push_str(chunk);
            changed = true;
        }
        if let Some(pf) = s.pending_proxy_focus.take() {
            s.proxy_focus_second = pf;
            changed = true;
        }
        if let Some(open) = s.pending_a11y_modal.take() {
            s.a11y_modal_open = open;
            changed = true;
        }
        if let Some(msg) = s.pending_live.take() {
            s.live_status = msg.to_owned();
            changed = true;
        }
        changed
    }

    let mut rt = Runtime::new(
        UrgentPropsApp {
            log: "init".to_owned(),
            live_status: "idle".to_owned(),
            ..Default::default()
        },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(poll);
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "UrgentProps");
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0)
            .is_some()
    );

    // Enter CommitCooldown via an isolated poll commit; an unchanged follow-up turn does NOT
    // arm a HoldingCommit deadline.
    rt.state.pending_chunk = Some(" x");
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0)
            .is_some()
    );
    assert_eq!(throttle, State::CommitCooldown { last_sync: t0 });
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(8))
            .is_none()
    );
    assert_eq!(throttle, State::CommitCooldown { last_sync: t0 });
    assert_eq!(throttle.deadline(), None);

    // 1. El::a11y_focused() change inside CommitCooldown flushes immediately (0 ms).
    rt.state.pending_proxy_focus = Some(true);
    rt.frame(1.0 / 60.0);
    let t1 = t0 + Duration::from_millis(16);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t1)
            .is_some(),
        "El::a11y_focused() change during poll commit must flush immediately"
    );
    assert_eq!(throttle.deadline(), None);

    // 2. El::a11y_modal() toggle inside CommitCooldown flushes immediately (0 ms).
    rt.state.pending_a11y_modal = Some(true);
    rt.frame(1.0 / 60.0);
    let t2 = t1 + Duration::from_millis(16);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t2)
            .is_some(),
        "El::a11y_modal() toggle during poll commit must flush immediately"
    );
    assert_eq!(throttle.deadline(), None);

    // 3. El::live_region content update inside CommitCooldown flushes immediately (0 ms).
    rt.state.pending_live = Some("3 files updated");
    rt.frame(1.0 / 60.0);
    let t3 = t2 + Duration::from_millis(16);
    let live_upd = link
        .update_paced(rt.core_mut(), &mut throttle, t3)
        .expect("El::live_region update during poll commit must flush immediately");
    assert_eq!(
        ak_node(&live_upd, "status").1.value(),
        Some("3 files updated")
    );
    assert_eq!(throttle.deadline(), None);

    // 4. Settling out of Holding (scroll motion ends) flushes immediately even when CommitWhy::POLL
    //    was also accumulated before settle.
    let t_scroll = t3 + SYNC_INTERVAL;
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_scroll)
            .is_none()
    );
    assert_eq!(throttle, State::Rest);

    let sc_rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("scroller"))
        .expect("scroller")
        .rect;
    let (sx, sy) = (
        sc_rect[0] + sc_rect[2] * 0.5,
        sc_rect[1] + sc_rect[3] * 0.8,
    );
    rt.touch(1, TouchPhase::Started, sx, sy, 0.0);
    rt.frame(1.0 / 60.0);
    rt.touch(1, TouchPhase::Moved, sx, sy - 40.0, 0.016);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_scroll_active());
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_scroll).is_none());
    assert_eq!(throttle, State::Defer { cap_due: t_scroll + MOTION_MAX_DEFER, settle_due: t_scroll + GEOMETRY_SETTLE_DEBOUNCE });

    // Hold scroll updates in Defer with only the 1000 ms safety cap, then end scroll and let
    // motion settle while a poll commit also lands.
    rt.touch(1, TouchPhase::Moved, sx, sy - 70.0, 0.032);
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(
            rt.core_mut(),
            &mut throttle,
            t_scroll + Duration::from_millis(16)
        )
        .is_none()
    );
    let t_s1 = t_scroll + Duration::from_millis(16);
    assert_eq!(throttle, State::Defer { cap_due: t_scroll + MOTION_MAX_DEFER, settle_due: t_s1 + GEOMETRY_SETTLE_DEBOUNCE });
    assert_eq!(throttle.deadline(), Some(t_s1 + GEOMETRY_SETTLE_DEBOUNCE));

    rt.touch(1, TouchPhase::Ended, sx, sy - 70.0, 0.048);
    for _ in 0..360 {
        rt.frame(1.0 / 60.0);
        if !rt.core().a11y_motion_active() {
            break;
        }
    }
    assert!(!rt.core().a11y_scroll_active());
    assert!(!rt.core().a11y_motion_active());
    rt.state.pending_chunk = Some(" after-scroll");
    rt.frame(1.0 / 60.0);
    let settled = link
        .update_paced(
            rt.core_mut(),
            &mut throttle,
            t_scroll + Duration::from_millis(24),
        )
        .expect("settling out of Holding must flush immediately even with CommitWhy::POLL");
    assert!(
        ak_node(&settled, "log")
            .1
            .value()
            .unwrap_or("")
            .ends_with(" after-scroll")
    );
    assert_eq!(throttle, State::Rest);
    assert_eq!(throttle.deadline(), None);
}
#[test]
fn spring_live_size_and_window_motion_pace_non_urgent_commits_while_keeping_urgent_immediate() {
    use crate::{Live as LiveValue, LiveText, Spring, TextEdit, text_input};

    struct MotionApp {
        width: f32,
        live_w: LiveValue<f32>,
        live_status: LiveText,
        tag: u32,
        clicks: u32,
        modal_open: bool,
        edit: TextEdit,
        live_msg: String,
    }

    fn view(s: &MotionApp, _: &mut Cx<MotionApp>) -> El {
        let mut root = col()
            .key("root")
            .size(360.0, 260.0)
            .child(el().key("sidebar").w(s.width).h(40.0))
            .child(
                el().key("spring-box")
                    .live_width(s.live_w.smooth(Spring::new(0.25, 0.0)))
                    .h(24.0),
            )
            .child(
                el().key("tag-btn")
                    .role("button")
                    .label(format!("Tag {} ({})", s.tag, s.clicks))
                    .size(120.0, 30.0)
                    .focusable(true)
                    .on_press(|s: &mut MotionApp| s.clicks += 1),
            )
            .child(
                el().key("other-btn")
                    .role("button")
                    .label("Other")
                    .size(120.0, 30.0)
                    .focusable(true)
                    .on_press(|_: &mut MotionApp| {}),
            )
            .child(
                text_input(&s.edit, crate::tok::type_::BODY)
                    .key("field")
                    .label("Prompt")
                    .single_line()
                    .w(200.0)
                    .on_edit(|s: &mut MotionApp| &mut s.edit),
            )
            .child(text("ready").key("live-txt").live_text(&s.live_status).h(20.0))
            .child(
                el().key("live-reg")
                    .live_region(LiveRegion::Polite)
                    .child(text(s.live_msg.clone()).h(20.0)),
            );
        if s.modal_open {
            root = root.child(
                el().key("dlg")
                    .role("dialog")
                    .label("Modal")
                    .size(200.0, 120.0)
                    .modal(true, |s: &mut MotionApp| s.modal_open = false),
            );
        }
        root
    }

    let live_w = LiveValue::new(80.0_f32);
    let live_status = LiveText::new("ready");
    let mut rt = Runtime::new(
        MotionApp {
            width: 80.0,
            live_w: live_w.clone(),
            live_status: live_status.clone(),
            tag: 0,
            clicks: 0,
            modal_open: false,
            edit: TextEdit::default(),
            live_msg: "idle".to_owned(),
        },
        view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    let mut throttle = State::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "Motion");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_some());
    assert!(!rt.core().a11y_motion_active());

    // 1. Non-animated click flushes immediately (0 ms) at Rest.
    let btn_rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("tag-btn"))
        .expect("tag-btn")
        .rect;
    let (bx, by) = (btn_rect[0] + btn_rect[2] * 0.5, btn_rect[1] + btn_rect[3] * 0.5);
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    assert!(!rt.core().a11y_motion_active());
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0).is_some(),
        "non-animated click must flush immediately"
    );

    // 2. Layout spring animation arms `a11y_motion_active` and defers non-urgent commits.
    rt.update(|s, tx| {
        s.width = 220.0;
        tx.motion(Spring::new(0.35, 0.0));
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().animating, "spring transition must be animating");
    assert!(rt.core().a11y_motion_active(), "spring animation must set motion_active");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t0).is_none());
    assert_eq!(throttle, State::Defer { cap_due: t0 + MOTION_MAX_DEFER, settle_due: t0 + GEOMETRY_SETTLE_DEBOUNCE });
    assert_eq!(throttle.deadline(), Some(t0 + GEOMETRY_SETTLE_DEBOUNCE));

    rt.update(|s, _| s.tag += 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_motion_active());
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t0 + Duration::from_millis(16))
            .is_none(),
        "non-urgent commit during active spring animation must stay deferred"
    );
    assert_eq!(throttle.deadline(), Some(t0 + Duration::from_millis(16) + GEOMETRY_SETTLE_DEBOUNCE));

    // 2b. User pointer input (CommitWhy::INPUT) during active spring animation flushes at 0 ms,
    //     while the next geometry-only spring tick stays deferred in State::Defer.
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 2);
    assert!(rt.core().a11y_motion_active());
    assert!(crate::a11y::tree::dirty_state(rt.core().semantic_view()).urgent_semantic_dirty);
    let t_input = t0 + Duration::from_millis(20);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_input).is_some(),
        "CommitWhy::INPUT button press must flush at 0 ms during active spring animation"
    );
    assert_eq!(throttle, State::Defer { cap_due: t0 + MOTION_MAX_DEFER, settle_due: t_input + GEOMETRY_SETTLE_DEBOUNCE });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_motion_active());
    assert!(!crate::a11y::tree::dirty_state(rt.core().semantic_view()).urgent_semantic_dirty);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t_input + Duration::from_millis(2))
            .is_none(),
        "geometry-only spring tick after CommitWhy::INPUT must remain deferred"
    );

    // 3. Urgent accessibility events flush at 0 ms even during active spring animation:
    //    focus move, editable-field typing & caret/selection move, live-text update, live-region
    //    update, Tx::announce, and modal toggle.
    let t1 = t0 + Duration::from_millis(24);
    let _ = rt.update_if(|_, tx| {
        tx.focus("field", true);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t1).is_some(),
        "focus change must flush at 0 ms during active spring animation"
    );

    // Editable-field text edit and caret/selection move inside focused TextInput flush at 0 ms.
    let t1a = t1 + Duration::from_millis(4);
    rt.update(|s, _| {
        s.edit.text.push_str("hi");
        s.edit.anchor = 2;
        s.edit.focus = 2;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_motion_active());
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t1a).is_some(),
        "editable-field text edit must flush at 0 ms during active spring animation"
    );

    let t1b = t1a + Duration::from_millis(4);
    rt.update(|s, _| {
        s.edit.anchor = 0;
        s.edit.focus = 2;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_motion_active());
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t1b).is_some(),
        "editable-field caret/selection move must flush at 0 ms during active spring animation"
    );

    let t2 = t1 + Duration::from_millis(12);
    live_status.set("loading...");
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t2).is_some(),
        "LiveText edit must flush at 0 ms during active spring animation"
    );

    let t3 = t2 + Duration::from_millis(12);
    rt.update(|s, _| s.live_msg = "2 results".to_owned());
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t3).is_some(),
        "live-region change must flush at 0 ms during active spring animation"
    );

    let t4 = t3 + Duration::from_millis(12);
    let _ = rt.update_if(|_, tx| {
        tx.announce("Saved", LiveRegion::Polite);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t4).is_some(),
        "Tx::announce must flush at 0 ms during active spring animation"
    );

    let t5 = t4 + Duration::from_millis(12);
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t5).is_some(),
        "modal toggle must flush at 0 ms during active spring animation"
    );
    rt.update(|s, _| s.modal_open = false);
    rt.frame(1.0 / 60.0);
    let _ = link.update_paced(rt.core_mut(), &mut throttle, t5 + Duration::from_millis(8));

    // Settle the layout spring.
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt.core().a11y_motion_active() {
            break;
        }
    }
    assert!(!rt.core().a11y_motion_active());
    let _ = link.update_paced(rt.core_mut(), &mut throttle, t5 + SYNC_INTERVAL);

    // 4. `live_size_springs` arms `a11y_motion_active`.
    live_w.set(180.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().has_live_size_springs());
    assert!(rt.core().a11y_motion_active());
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt.core().a11y_motion_active() {
            break;
        }
    }
    assert!(!rt.core().a11y_motion_active());

    // 5. `host.window_motion_moving` arms `a11y_motion_active`.
    rt.core_mut().host.window_motion_moving = true;
    assert!(rt.core().a11y_motion_active());
    rt.core_mut().host.window_motion_moving = false;
    assert!(!rt.core().a11y_motion_active());
}

#[test]
fn urgent_motion_turn_preserves_defer_cap_until_deadline() {
    let t0 = crate::time::now();
    let cap = t0 + MOTION_MAX_DEFER;
    let mut state = State::Defer { cap_due: cap, settle_due: t0 + GEOMETRY_SETTLE_DEBOUNCE };
    let t_early = t0 + Duration::from_millis(100);
    let before_settle = Event::Turn { now: t_early, motion: true, streaming: false, urgent: true, geometry_only_dirty: false };
    assert!(!is_defer_deadline(state, before_settle));
    assert_eq!(step(&mut state, before_settle).into_iter().collect::<Vec<_>>(), [Effect::SyncNow]);
    assert_eq!(state, State::Defer { cap_due: cap, settle_due: t_early + GEOMETRY_SETTLE_DEBOUNCE });
    // Once settle_due expires (even before cap_due), an urgent motion turn leaves Defer into
    // SettleCooldown so paced_bounds_mode flushes settled bounds with BoundsMode::Emit.
    let t_mid = t0 + Duration::from_millis(400);
    let past_settle = Event::Turn { now: t_mid, motion: true, streaming: false, urgent: true, geometry_only_dirty: false };
    assert!(!is_defer_deadline(state, past_settle));
    assert_eq!(step(&mut state, past_settle).into_iter().collect::<Vec<_>>(), [Effect::SyncNow]);
    assert_eq!(state, State::SettleCooldown { last_sync: t_mid });
    assert_eq!(state.deadline(), None);
    let mut capped = State::Defer { cap_due: cap, settle_due: cap };
    let at_cap = Event::Turn { now: cap, motion: true, streaming: false, urgent: true, geometry_only_dirty: false };
    assert!(is_defer_deadline(capped, at_cap));
    assert_eq!(step(&mut capped, at_cap).into_iter().collect::<Vec<_>>(), [Effect::SyncNow]);
    assert_eq!(capped, State::SettleCooldown { last_sync: cap });
    let next_cap = cap + MOTION_MAX_DEFER;
    let next_state = State::Defer { cap_due: next_cap, settle_due: next_cap };
    let past_cap = Event::Turn { now: next_cap + Duration::from_millis(5), motion: true, streaming: false, urgent: true, geometry_only_dirty: false };
    assert!(is_defer_deadline(next_state, past_cap));
}

#[path = "throttle_settle_tests.rs"]
mod settle_tests;
