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
fn hit_region_only_commit_superseding_wp_presentation_fires_presented_not_discarded() {
    let (mut overlay, handle, _) = make_overlay();
    overlay.mark_shown_for_test();
    let scanout = crate::time::now() + Duration::from_millis(8);

    // Frame 1 draws with Tx::after_presented on a shown layer-shell overlay (feedback seq 1).
    handle.after_presented(|s, outcome, _| s.outcomes.push(("f1", outcome)));
    overlay.sync_after_presented();
    let ids1 = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids1, Some(WaitKind::WaylandPresentation(1)));

    // wl_surface.frame done must NOT fire wp_presentation waits.
    overlay.on_layer_frames_done(&[1]);
    assert!(overlay.rt.state.outcomes.is_empty());

    // Before the compositor repaints, OverlayCore::unchanged_frame sees a hit-region-only change
    // and performs a bufferless layer commit, re-arming wp_presentation_feedback onto seq 2.
    let mut armed = None;
    overlay.unchanged_frame_with_commit(|core| {
        armed = core.rearm_wayland_presentation_with(|| Some(2));
    });
    assert_eq!(armed, Some(2), "hit-region-only commit on shown overlay must re-arm feedback");

    // Compositor sends wp_presentation_feedback.discarded for superseded commit 1.
    overlay.apply_wayland_presentation_outcomes(&[(1, PresentedOutcome::Discarded)]);
    assert!(
        overlay.rt.state.outcomes.is_empty(),
        "superseded commit while overlay is still shown must not fire Discarded"
    );
    assert!(overlay.after_presented.has_in_flight_wayland_presentation());

    // Compositor scans out commit 2 (showing Frame 1's buffer with updated hit regions).
    overlay.apply_wayland_presentation_outcomes(&[(2, PresentedOutcome::Presented(Some(scanout)))]);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("f1", PresentedOutcome::Presented(Some(scanout)))]
    );
    assert!(overlay.after_presented.is_empty());
}

#[test]
fn wp_presentation_discarded_while_shown_rearms_and_only_discards_on_hide_close_or_loss() {
    let (mut overlay, handle, _) = make_overlay();
    overlay.mark_shown_for_test();
    let scanout = crate::time::now() + Duration::from_millis(12);

    // 1. Unanticipated discarded while shown (no pre-armed seq) stays pending until next commit.
    handle.after_presented(|s, outcome, _| s.outcomes.push(("rearmed_after_discard", outcome)));
    overlay.sync_after_presented();
    let ids1 = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids1, Some(WaitKind::WaylandPresentation(1)));

    overlay.apply_wayland_presentation_outcomes(&[(1, PresentedOutcome::Discarded)]);
    assert!(overlay.rt.state.outcomes.is_empty());
    assert!(overlay.after_presented.has_pending_wayland_presentation());
    assert!(!overlay.after_presented.has_in_flight_wayland_presentation());

    assert_eq!(overlay.rearm_wayland_presentation_with(|| Some(2)), Some(2));
    assert!(overlay.after_presented.has_in_flight_wayland_presentation());
    overlay.apply_wayland_presentation_outcomes(&[(2, PresentedOutcome::Presented(Some(scanout)))]);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("rearmed_after_discard", PresentedOutcome::Presented(Some(scanout)))]
    );

    // 2. Discarded while shown then hidden -> Discarded fires ONLY on hide.
    handle.after_presented(|s, outcome, _| s.outcomes.push(("hidden_after_supersede", outcome)));
    overlay.sync_after_presented();
    let ids2 = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids2, Some(WaitKind::WaylandPresentation(3)));
    assert_eq!(overlay.rearm_wayland_presentation_with(|| Some(4)), Some(4));
    overlay.apply_wayland_presentation_outcomes(&[(3, PresentedOutcome::Discarded)]);
    assert_eq!(overlay.rt.state.outcomes.len(), 1, "still shown: must not fire Discarded yet");
    overlay.hide();
    assert_eq!(
        overlay.rt.state.outcomes.last(),
        Some(&("hidden_after_supersede", PresentedOutcome::Discarded))
    );
    assert!(overlay.after_presented.is_empty());

    // 3. Discarded while shown then layer_closed (surface lost) -> Discarded fires on loss.
    overlay.mark_shown_for_test();
    handle.after_presented(|s, outcome, _| s.outcomes.push(("lost_after_discard", outcome)));
    overlay.sync_after_presented();
    let ids3 = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids3, Some(WaitKind::WaylandPresentation(5)));
    overlay.apply_wayland_presentation_outcomes(&[(5, PresentedOutcome::Discarded)]);
    assert_eq!(overlay.rt.state.outcomes.len(), 2, "still shown: must not fire Discarded yet");
    overlay.layer_closed(None);
    assert_eq!(
        overlay.rt.state.outcomes.last(),
        Some(&("lost_after_discard", PresentedOutcome::Discarded))
    );
    assert!(overlay.after_presented.is_empty());

    // 4. Discarded while shown then host closed -> Discarded fires on close.
    overlay.mark_shown_for_test();
    handle.after_presented(|s, outcome, _| s.outcomes.push(("closed_after_discard", outcome)));
    overlay.sync_after_presented();
    let ids4 = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids4, Some(WaitKind::WaylandPresentation(6)));
    overlay.apply_wayland_presentation_outcomes(&[(6, PresentedOutcome::Discarded)]);
    assert_eq!(overlay.rt.state.outcomes.len(), 3, "still shown: must not fire Discarded yet");
    overlay.close_host();
    assert_eq!(
        overlay.rt.state.outcomes.last(),
        Some(&("closed_after_discard", PresentedOutcome::Discarded))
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

fn rest_static_overlay(overlay: &mut Overlay<State>, wakes: &AtomicUsize) {
    let cfg = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 40,
        height: 20,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::PreMultiplied,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let mut snap = None;
    crate::window::Presented::record_core(&mut snap, overlay.rt.core(), &cfg, false);
    overlay.quiet.step(super::super::frame::QuietEvent::Presented(snap));
    overlay.dirty = false;
    overlay.idle = true;
    overlay.runtime_idle = true;
    wakes.store(0, Ordering::Relaxed);
}

fn gate_turn(overlay: &Overlay<State>) -> super::super::frame::Turn {
    super::super::frame::turn(
        super::super::frame::Gate {
            prewarm: false,
            occluded: overlay.presence.occluded(),
            awaiting_frame: false,
            dirty: overlay.dirty || overlay.rt.core().has_pending_after_presented(),
            idle: overlay.idle,
            retry: None,
            missed_this_turn: false,
            held: overlay.frame_hold.is_holding(),
        },
        crate::time::now,
    )
}

#[test]
fn last_sequence_discard_on_visible_static_overlay_retries_once_and_completes_on_present() {
    let (mut overlay, handle, wakes) = make_overlay();
    overlay.mark_shown_for_test();
    let scanout = crate::time::now() + Duration::from_millis(16);

    handle.after_presented(|s, outcome, _| s.outcomes.push(("static", outcome)));
    overlay.sync_after_presented();
    let ids = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandPresentation(1)));

    // Static overlay rests with a cached presented snapshot and zero pending redraws.
    rest_static_overlay(&mut overlay, &wakes);
    assert!(overlay.quiet.presented().is_some());
    assert_eq!(gate_turn(&overlay), super::super::frame::Turn::Rest);

    // Last tracked feedback is discarded while the overlay stays shown: schedules exactly one
    // follow-up commit and forgets the resting snapshot so identical-frame skip does not drop it.
    overlay.apply_wayland_presentation_outcomes(&[(1, PresentedOutcome::Discarded)]);
    assert!(overlay.rt.state.outcomes.is_empty(), "discard must not fabricate completion");
    assert!(overlay.after_presented.has_pending_wayland_presentation());
    assert!(!overlay.after_presented.has_in_flight_wayland_presentation());
    assert!(overlay.dirty, "last-sequence discard must request a follow-up commit");
    assert!(overlay.quiet.presented().is_none(), "must forget cached snapshot to bypass quiet skip");
    assert_eq!(wakes.load(Ordering::Relaxed), 1, "must wake the event loop once");
    assert_eq!(gate_turn(&overlay), super::super::frame::Turn::Draw);

    // Follow-up commit re-arms feedback onto seq 2 and returns the overlay to rest.
    assert_eq!(overlay.rearm_wayland_presentation_with(|| Some(2)), Some(2));
    assert!(overlay.after_presented.has_in_flight_wayland_presentation());
    rest_static_overlay(&mut overlay, &wakes);

    // When the retry commit actually scans out, the pending callback completes with its timestamp.
    overlay.apply_wayland_presentation_outcomes(&[(2, PresentedOutcome::Presented(Some(scanout)))]);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("static", PresentedOutcome::Presented(Some(scanout)))]
    );
    assert!(overlay.after_presented.is_empty());
}

#[test]
fn retry_commit_also_discarded_stops_retrying_and_waits_for_real_commit() {
    let (mut overlay, handle, wakes) = make_overlay();
    overlay.mark_shown_for_test();
    let later_scanout = crate::time::now() + Duration::from_millis(50);

    handle.after_presented(|s, outcome, _| s.outcomes.push(("dark_output", outcome)));
    overlay.sync_after_presented();
    let ids = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandPresentation(1)));
    rest_static_overlay(&mut overlay, &wakes);

    // First discard triggers the single bounded retry.
    overlay.apply_wayland_presentation_outcomes(&[(1, PresentedOutcome::Discarded)]);
    assert!(overlay.dirty);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    // Retry commit arms seq 2 and rests again.
    assert_eq!(overlay.rearm_wayland_presentation_with(|| Some(2)), Some(2));
    rest_static_overlay(&mut overlay, &wakes);

    // Retry commit is ALSO discarded (occluded / DPMS-off / dark output): NO second retry!
    overlay.apply_wayland_presentation_outcomes(&[(2, PresentedOutcome::Discarded)]);
    assert!(overlay.rt.state.outcomes.is_empty(), "must not fabricate Presented or Discarded");
    assert!(overlay.after_presented.has_pending_wayland_presentation());
    assert!(!overlay.after_presented.has_in_flight_wayland_presentation());
    assert!(!overlay.dirty, "must not schedule a second retry commit on dark/idle output");
    assert!(overlay.quiet.presented().is_some(), "must keep resting snapshot intact");
    assert_eq!(wakes.load(Ordering::Relaxed), 0, "must not wake the event loop again");
    assert_eq!(gate_turn(&overlay), super::super::frame::Turn::Rest);

    // Later, a real commit happens (seq 3) and presents -> callback completes cleanly.
    assert_eq!(overlay.rearm_wayland_presentation_with(|| Some(3)), Some(3));
    overlay.apply_wayland_presentation_outcomes(&[(3, PresentedOutcome::Presented(Some(later_scanout)))]);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("dark_output", PresentedOutcome::Presented(Some(later_scanout)))]
    );
    assert!(overlay.after_presented.is_empty());
}

#[test]
fn discard_with_newer_sequence_in_flight_does_not_schedule_redundant_retry() {
    let (mut overlay, handle, wakes) = make_overlay();
    overlay.mark_shown_for_test();
    let scanout = crate::time::now() + Duration::from_millis(10);

    // Case 1: superseding commit already pre-armed onto the same batch (seqs [1, 2]).
    handle.after_presented(|s, outcome, _| s.outcomes.push(("superseded", outcome)));
    overlay.sync_after_presented();
    let ids = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandPresentation(1)));
    assert_eq!(overlay.rearm_wayland_presentation_with(|| Some(2)), Some(2));
    rest_static_overlay(&mut overlay, &wakes);

    overlay.apply_wayland_presentation_outcomes(&[(1, PresentedOutcome::Discarded)]);
    assert!(overlay.rt.state.outcomes.is_empty());
    assert!(overlay.after_presented.has_in_flight_wayland_presentation());
    assert!(!overlay.dirty, "discard with seq 2 in flight must not schedule a redraw");
    assert!(overlay.quiet.presented().is_some());
    assert_eq!(wakes.load(Ordering::Relaxed), 0);
    assert_eq!(gate_turn(&overlay), super::super::frame::Turn::Rest);

    // If seq 2 later presents, callback fires without ever spending a retry.
    overlay.apply_wayland_presentation_outcomes(&[(2, PresentedOutcome::Presented(Some(scanout)))]);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("superseded", PresentedOutcome::Presented(Some(scanout)))]
    );

    // Case 2: batched outcomes in one poll where seq 3 discards and seq 4 presents.
    handle.after_presented(|s, outcome, _| s.outcomes.push(("batched", outcome)));
    overlay.sync_after_presented();
    let ids2 = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids2, Some(WaitKind::WaylandPresentation(3)));
    assert_eq!(overlay.rearm_wayland_presentation_with(|| Some(4)), Some(4));
    rest_static_overlay(&mut overlay, &wakes);

    overlay.apply_wayland_presentation_outcomes(&[
        (3, PresentedOutcome::Discarded),
        (4, PresentedOutcome::Presented(Some(scanout))),
    ]);
    assert_eq!(
        overlay.rt.state.outcomes.last(),
        Some(&("batched", PresentedOutcome::Presented(Some(scanout))))
    );
    assert_eq!(wakes.load(Ordering::Relaxed), 0, "no retry wake when batch already presented");
    assert!(overlay.after_presented.is_empty());
}

#[test]
fn discard_on_hidden_fading_occluded_or_closing_overlay_does_not_schedule_retry() {
    let now = crate::time::now();

    // 1. Hidden overlay: discard after hide() finds empty tracker and never schedules a commit.
    let (mut overlay, handle, wakes) = make_overlay();
    overlay.mark_shown_for_test();
    handle.after_presented(|s, outcome, _| s.outcomes.push(("hidden", outcome)));
    overlay.sync_after_presented();
    let ids = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandPresentation(1)));
    overlay.hide();
    rest_static_overlay(&mut overlay, &wakes);
    overlay.apply_wayland_presentation_outcomes(&[(1, PresentedOutcome::Discarded)]);
    assert!(!overlay.dirty);
    assert_eq!(wakes.load(Ordering::Relaxed), 0);

    // 2. Hidden presence with a tracked batch still present must NOT schedule a retry.
    let (mut overlay, handle, wakes) = make_overlay();
    handle.after_presented(|s, outcome, _| s.outcomes.push(("not_shown", outcome)));
    overlay.sync_after_presented();
    let ids = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandPresentation(2)));
    rest_static_overlay(&mut overlay, &wakes);
    overlay.apply_wayland_presentation_outcomes(&[(2, PresentedOutcome::Discarded)]);
    assert!(!overlay.dirty, "hidden overlay must not request a retry commit");
    assert_eq!(wakes.load(Ordering::Relaxed), 0);

    // 3. Fading-out (closing) overlay must NOT schedule a retry.
    let (mut overlay, handle, wakes) = make_overlay();
    overlay.mark_shown_for_test();
    handle.after_presented(|s, outcome, _| s.outcomes.push(("fading", outcome)));
    overlay.sync_after_presented();
    let ids = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandPresentation(3)));
    overlay.presence = super::super::presence::Presence::FadingOut {
        until: now + Duration::from_millis(120),
        length: Duration::from_millis(120),
        occluded: false,
    };
    rest_static_overlay(&mut overlay, &wakes);
    overlay.apply_wayland_presentation_outcomes(&[(3, PresentedOutcome::Discarded)]);
    assert!(!overlay.dirty, "fading-out overlay must not request a retry commit");
    assert_eq!(wakes.load(Ordering::Relaxed), 0);

    // 4. Occluded overlay must NOT schedule a retry.
    let (mut overlay, handle, wakes) = make_overlay();
    overlay.mark_shown_for_test();
    handle.after_presented(|s, outcome, _| s.outcomes.push(("occluded", outcome)));
    overlay.sync_after_presented();
    let ids = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandPresentation(4)));
    overlay.presence = super::super::presence::Presence::Shown { occluded: true };
    rest_static_overlay(&mut overlay, &wakes);
    overlay.apply_wayland_presentation_outcomes(&[(4, PresentedOutcome::Discarded)]);
    assert!(!overlay.dirty, "occluded overlay must not request a retry commit");
    assert_eq!(wakes.load(Ordering::Relaxed), 0);

    // 5. Delivered callback calling tx.close_window() hides the overlay in the same poll,
    //    discarding the remaining awaiting batch without scheduling any retry commit.
    let (mut overlay, handle, wakes) = make_overlay();
    overlay.mark_shown_for_test();
    handle.after_presented(|s, outcome, tx| {
        s.outcomes.push(("closer", outcome));
        tx.close_window();
    });
    overlay.sync_after_presented();
    let ids_close = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids_close, Some(WaitKind::WaylandPresentation(5)));
    handle.after_presented(|s, outcome, _| s.outcomes.push(("other", outcome)));
    overlay.sync_after_presented();
    let ids_other = overlay.rt.core_mut().take_after_presented();
    overlay.record_overlay_presented(ids_other, Some(WaitKind::WaylandPresentation(6)));
    rest_static_overlay(&mut overlay, &wakes);

    overlay.apply_wayland_presentation_outcomes(&[
        (5, PresentedOutcome::Presented(Some(now))),
        (6, PresentedOutcome::Discarded),
    ]);
    assert!(!overlay.presence.drawing(), "tx.close_window() hid the overlay");
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![
            ("closer", PresentedOutcome::Presented(Some(now))),
            ("other", PresentedOutcome::Discarded),
        ]
    );
    assert!(overlay.after_presented.is_empty());
    assert_eq!(wakes.load(Ordering::Relaxed), 0, "closing callback must not schedule a retry wake");
}