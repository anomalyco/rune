use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::super::{Overlay, OverlayHandle, OverlaySpec};
use crate::frame::after_presented::WaitKind;
use crate::{AppSpec, Cx, El, PresentedOutcome, el};

#[derive(Default)]
struct State {
    outcomes: Vec<(&'static str, PresentedOutcome)>,
    requeue_count: usize,
    requeue_on_discard: bool,
    close_on_present: bool,
    label: &'static str,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let _ = s.label;
    el().size(20.0, 20.0)
}

fn make_overlay() -> (Overlay<State>, OverlayHandle<State>, Arc<AtomicUsize>) {
    let app = AppSpec::new("hud", (40.0, 20.0), State::default, view);
    let spec = OverlaySpec::new("hud", app.size, view);
    let (mut overlay, handle) = Overlay::new(spec, State::default(), &app);
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    let noop = Arc::new(|| {});
    overlay.connect(
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); }),
        noop.clone(),
        noop,
        Default::default(),
    );
    wakes.store(0, Ordering::Relaxed);
    overlay.rt.frame(0.0);
    (overlay, handle, wakes)
}

#[test]
fn queued_while_hidden_waits_for_show_and_fires_after_present_not_before() {
    let (mut overlay, handle, wakes) = make_overlay();
    assert!(!overlay.presence.drawing(), "starts hidden");

    // Queue via OverlayHandle::after_presented while already hidden.
    handle.after_presented(|s, outcome, _| s.outcomes.push(("handle", outcome)));
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    overlay.sync_after_presented();
    assert!(overlay.rt.core().has_pending_after_presented(), "must remain pending while hidden");
    assert!(overlay.rt.state.outcomes.is_empty(), "must not fire before show");

    // Prewarm does not consume pending callbacks; hiding while already hidden does not discard them.
    overlay.hide();
    assert!(overlay.rt.core().has_pending_after_presented(), "hide while already hidden keeps callback waiting for next show");
    assert!(overlay.rt.state.outcomes.is_empty());

    // Show the overlay and simulate its first visible frame presenting (NextTurn host).
    overlay.mark_shown_for_test();
    let ids = overlay.rt.core_mut().take_after_presented();
    assert_eq!(ids.len(), 1);
    wakes.store(0, Ordering::Relaxed);
    overlay.record_overlay_presented(ids, Some(WaitKind::NextTurn { ready: false }));
    assert_eq!(wakes.load(Ordering::Relaxed), 1, "NextTurn wait wakes the loop");

    // Still in the commit's turn: must not fire yet.
    overlay.poll_after_presented();
    assert!(overlay.rt.state.outcomes.is_empty(), "must not fire before the turn after commit");

    // Next turn arrives: fires once with Presented(None).
    overlay.after_presented_new_turn();
    overlay.poll_after_presented();
    assert_eq!(overlay.rt.state.outcomes, vec![("handle", PresentedOutcome::Presented(None))]);

    // Polling again never fires a second time.
    overlay.poll_after_presented();
    assert_eq!(overlay.rt.state.outcomes.len(), 1);
}

#[test]
fn wl_surface_frame_fallback_fires_presented_none_after_done_and_not_before() {
    let (mut overlay, handle, _) = make_overlay();
    overlay.mark_shown_for_test();

    handle.after_presented(|s, outcome, _| s.outcomes.push(("first", outcome)));
    overlay.sync_after_presented();
    overlay.rt.update_if(|_, tx| {
        tx.after_presented(|s: &mut State, outcome, _| s.outcomes.push(("second", outcome)));
        false
    });

    let ids = overlay.rt.core_mut().take_after_presented();
    assert_eq!(ids.len(), 2);
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandFrame(77)));

    // Before wl_callback.done arrives, nothing fires (even across new turns).
    overlay.after_presented_new_turn();
    overlay.poll_after_presented();
    overlay.on_layer_frames_done(&[76]);
    assert!(overlay.rt.state.outcomes.is_empty());

    // Compositor sends wl_callback.done(77): both callbacks run once in FIFO order with Presented(None).
    overlay.on_layer_frames_done(&[77]);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![
            ("first", PresentedOutcome::Presented(None)),
            ("second", PresentedOutcome::Presented(None)),
        ]
    );
    assert!(overlay.after_presented.is_empty());
}

#[test]
fn wp_presentation_presented_and_discarded_preserve_distinct_outcomes() {
    let (mut overlay, handle, _) = make_overlay();
    overlay.mark_shown_for_test();
    let scanout = crate::time::now() + Duration::from_millis(8);

    // Frame 1: wp_presentation_feedback.presented with real scanout Instant.
    handle.after_presented(|s, outcome, _| s.outcomes.push(("f1", outcome)));
    overlay.sync_after_presented();
    let ids1 = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids1, Some(WaitKind::WaylandPresentation(1)));

    // Frame 2: wp_presentation_feedback.discarded.
    handle.after_presented(|s, outcome, _| s.outcomes.push(("f2", outcome)));
    overlay.sync_after_presented();
    let ids2 = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids2, Some(WaitKind::WaylandPresentation(2)));

    // wl_surface.frame done must NOT fire wp_presentation waits.
    overlay.on_layer_frames_done(&[1, 2]);
    assert!(overlay.rt.state.outcomes.is_empty());

    // Deliver wp_presentation outcomes directly through tracker + deliver path.
    let mut done = Vec::new();
    overlay.core.after_presented.complete_wayland_presentation(1, PresentedOutcome::Presented(Some(scanout)), &mut done);
    overlay.core.after_presented.complete_wayland_presentation(2, PresentedOutcome::Discarded, &mut done);
    assert_eq!(done.len(), 2);
    for (id, outcome) in done {
        let mut temp = vec![(id, outcome)];
        let ids_only: Vec<_> = temp.drain(..).collect();
        // Exercise deliver via overlay core
        let (core, app_rt) = (&mut overlay.core, &mut overlay.rt);
        let (rt_core, mut driver) = app_rt.split_mut();
        for (cb_id, res) in ids_only {
            assert!(rt_core.deliver_after_presented(&mut driver, cb_id, res));
        }
        let _ = core;
    }

    assert_eq!(
        overlay.rt.state.outcomes,
        vec![
            ("f1", PresentedOutcome::Presented(Some(scanout))),
            ("f2", PresentedOutcome::Discarded),
        ]
    );
    assert!(overlay.after_presented.is_empty());
}

#[test]
fn hide_while_waiting_reports_discarded_and_close_while_hidden_reports_discarded() {
    let (mut overlay, handle, wakes) = make_overlay();
    overlay.mark_shown_for_test();

    // One in-flight waiting on compositor, plus one pending queued while shown.
    handle.after_presented(|s, outcome, _| s.outcomes.push(("in_flight", outcome)));
    overlay.sync_after_presented();
    let ids = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandFrame(5)));

    handle.after_presented(|s, outcome, _| s.outcomes.push(("pending_while_shown", outcome)));
    overlay.sync_after_presented();

    // Hiding while waiting reports Discarded for both.
    overlay.hide();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![
            ("in_flight", PresentedOutcome::Discarded),
            ("pending_while_shown", PresentedOutcome::Discarded),
        ]
    );
    assert!(overlay.after_presented.is_empty());
    assert!(!overlay.rt.core().has_pending_after_presented());

    // Queue another callback while now hidden: stays waiting, then close_host reports Discarded.
    handle.after_presented(|s, outcome, _| s.outcomes.push(("hidden_then_closed", outcome)));
    handle.close();
    overlay.close_host();
    assert_eq!(
        overlay.rt.state.outcomes.last(),
        Some(&("hidden_then_closed", PresentedOutcome::Discarded))
    );

    // Late calls on a closed handle do not wake the loop or enqueue.
    wakes.store(0, Ordering::Relaxed);
    handle.after_presented(|s, outcome, _| s.outcomes.push(("late", outcome)));
    assert_eq!(wakes.load(Ordering::Relaxed), 0);
    assert_eq!(overlay.rt.state.outcomes.len(), 3);
}

#[test]
fn surface_refused_and_layer_closed_report_discarded() {
    let (mut overlay, handle, _) = make_overlay();
    overlay.mark_shown_for_test();

    handle.after_presented(|s, outcome, _| s.outcomes.push(("lost", outcome)));
    overlay.sync_after_presented();
    let ids = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandPresentation(9)));

    overlay.layer_closed(None);
    assert_eq!(overlay.rt.state.outcomes, vec![("lost", PresentedOutcome::Discarded)]);
    assert!(overlay.after_presented.is_empty());
}

#[test]
fn callback_closing_overlay_hides_immediately_and_requeue_during_close_is_bounded() {
    let (mut overlay, handle, _) = make_overlay();
    overlay.rt.state.close_on_present = true;
    overlay.mark_shown_for_test();

    handle.after_presented(|s, outcome, tx| {
        s.outcomes.push(("closer", outcome));
        if s.close_on_present {
            tx.close_window();
        }
    });
    overlay.sync_after_presented();
    let ids = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandFrame(1)));

    overlay.on_layer_frames_done(&[1]);
    assert_eq!(overlay.rt.state.outcomes, vec![("closer", PresentedOutcome::Presented(None))]);
    assert!(!overlay.presence.drawing(), "tx.close() from after_presented must hide the overlay");

    // Re-queueing inside a Discarded callback during close_host must be bounded and terminate.
    fn arm_requeue(tx: &mut crate::Tx) {
        tx.after_presented(|s: &mut State, outcome, tx| {
            s.requeue_count += 1;
            if s.requeue_on_discard && outcome.is_discarded() {
                arm_requeue(tx);
            }
        });
    }
    overlay.rt.state.requeue_on_discard = true;
    overlay.rt.update(|_, tx| arm_requeue(tx));
    overlay.close_after_presented();
    assert!(overlay.rt.state.requeue_count > 0 && overlay.rt.state.requeue_count <= 64);
    assert!(!overlay.rt.core().has_pending_after_presented());
}