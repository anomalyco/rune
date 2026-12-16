use std::time::Duration;

use super::{
    AfterPresentedQueue, AfterPresentedTracker, MAX_PENDING, MAX_WAYLAND_DISCARD_RETRIES,
    PresentedOutcome, WaitKind, wayland_layer_wait,
};
use crate::window::Presented;
use crate::{Cx, El, Env, Runtime, Tx, el};

#[derive(Default)]
struct State {
    outcomes: Vec<PresentedOutcome>,
}

fn view(_: &State, _: &mut Cx<State>) -> El {
    el().size(40.0, 20.0)
}

fn surface_config() -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 40,
        height: 20,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::PreMultiplied,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

#[test]
fn tx_after_presented_is_cold_dedupes_clones_and_marks_frame_work() {
    let mut tx = Tx::default();
    assert!(tx.cold().is_none(), "unused Tx must not allocate TxCold");
    assert!(!tx.frame_work());

    tx.after_presented(|s: &mut State, outcome, _| s.outcomes.push(outcome));
    assert!(tx.cold().is_some());
    assert!(tx.frame_work(), "after_presented must count as frame work so update_if(false) still draws");

    // Clones share the callback slot and only the first take succeeds.
    let cloned = tx.clone();
    let mut queue = AfterPresentedQueue::default();
    for req in tx.take_cold(|cold| &mut cold.after_presented) {
        queue.enqueue(req);
    }
    for req in cloned.cold().unwrap().after_presented.iter().cloned() {
        queue.enqueue(req);
    }
    assert_eq!(queue.take_pending().len(), 1);
    assert_eq!(queue.len_callbacks(), 1);
}

#[test]
fn presented_outcome_distinguishes_fallback_from_discarded() {
    let at = crate::time::now();
    let timed = PresentedOutcome::Presented(Some(at));
    let fallback = PresentedOutcome::Presented(None);
    let discarded = PresentedOutcome::Discarded;

    assert!(timed.is_presented());
    assert!(!timed.is_discarded());
    assert_eq!(timed.presented_at(), Some(at));

    assert!(fallback.is_presented());
    assert!(!fallback.is_discarded());
    assert_eq!(fallback.presented_at(), None);
    assert_ne!(fallback, discarded, "wl_surface.frame fallback must never conflate with Discarded");

    assert!(!discarded.is_presented());
    assert!(discarded.is_discarded());
    assert_eq!(discarded.presented_at(), None);
}

#[test]
fn wayland_layer_wait_prefers_wp_presentation_then_wl_frame_then_none() {
    assert_eq!(wayland_layer_wait(Some(7), Some(3)), Some(WaitKind::WaylandPresentation(7)));
    assert_eq!(wayland_layer_wait(None, Some(3)), Some(WaitKind::WaylandFrame(3)));
    assert_eq!(wayland_layer_wait(None, None), None);
}

#[test]
fn tracker_handles_wp_presentation_presented_and_superseded_discarded_without_conflation() {
    let base = crate::time::now() + Duration::from_secs(5);
    let mut tracker = AfterPresentedTracker::default();
    assert!(tracker.is_empty());

    assert!(tracker.push(WaitKind::WaylandPresentation(10), vec![1, 2]).is_empty());
    assert!(tracker.push(WaitKind::WaylandPresentation(11), vec![3]).is_empty());
    assert!(tracker.push(WaitKind::WaylandPresentation(12), vec![4]).is_empty());
    assert!(tracker.has_pending_wayland_presentation());
    assert!(tracker.has_in_flight_wayland_presentation());

    let mut out = Vec::new();
    // Unrelated wl_surface.frame done must not prematurely fire wp_presentation waits.
    tracker.complete_wayland_frame(10, &mut out);
    assert!(out.is_empty());

    // Frame 10 presented with a real scanout Instant.
    tracker.complete_wayland_presentation(10, PresentedOutcome::Presented(Some(base)), &mut out);
    assert_eq!(
        out,
        vec![
            (1, PresentedOutcome::Presented(Some(base))),
            (2, PresentedOutcome::Presented(Some(base))),
        ]
    );
    out.clear();

    // Frame 12 presented when clock_gettime failed: Presented(None), NOT Discarded.
    tracker.complete_wayland_presentation(12, PresentedOutcome::Presented(None), &mut out);
    assert_eq!(out, vec![(4, PresentedOutcome::Presented(None))]);
    out.clear();

    // Frame 11 discarded while surface is still shown (no pre-armed superseding seq): stays
    // pending awaiting the next commit instead of prematurely firing Discarded.
    tracker.complete_wayland_presentation(11, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty(), "compositor discarded while shown must not fire Discarded");
    assert!(tracker.has_pending_wayland_presentation());
    assert!(!tracker.has_in_flight_wayland_presentation());

    // Next commit re-arms feedback onto seq 13, and scanout delivers Presented(Some(at)).
    tracker.rearm_wayland_presentation(13);
    assert!(tracker.has_in_flight_wayland_presentation());
    let scanout = base + Duration::from_millis(16);
    tracker.complete_wayland_presentation(13, PresentedOutcome::Presented(Some(scanout)), &mut out);
    assert_eq!(out, vec![(3, PresentedOutcome::Presented(Some(scanout)))]);
    assert!(tracker.is_empty());
    assert!(!tracker.has_pending_wayland_presentation());
}

#[test]
fn tracker_rearm_carries_across_superseding_commits_and_keeps_early_presented() {
    let t1 = crate::time::now() + Duration::from_secs(5);
    let t2 = t1 + Duration::from_millis(8);
    let t3 = t2 + Duration::from_millis(8);
    let mut tracker = AfterPresentedTracker::default();
    let mut out = Vec::new();

    // Case 1: commit 1 superseded by two hit-region commits (2, 3) before repaint.
    assert!(tracker.push(WaitKind::WaylandPresentation(1), vec![10]).is_empty());
    tracker.rearm_wayland_presentation(2);
    tracker.rearm_wayland_presentation(3);
    tracker.complete_wayland_presentation(1, PresentedOutcome::Discarded, &mut out);
    tracker.complete_wayland_presentation(2, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty(), "superseded commits must not fire Discarded");
    assert!(tracker.has_in_flight_wayland_presentation());
    tracker.complete_wayland_presentation(3, PresentedOutcome::Presented(Some(t3)), &mut out);
    assert_eq!(out, vec![(10, PresentedOutcome::Presented(Some(t3)))]);
    assert!(tracker.is_empty());
    out.clear();

    // Case 2: commit 4 already scanned out right before superseding commit 5 arrived.
    assert!(tracker.push(WaitKind::WaylandPresentation(4), vec![20]).is_empty());
    tracker.rearm_wayland_presentation(5);
    tracker.complete_wayland_presentation(4, PresentedOutcome::Presented(Some(t1)), &mut out);
    assert_eq!(out, vec![(20, PresentedOutcome::Presented(Some(t1)))]);
    assert!(tracker.is_empty());
    out.clear();
    // Late outcome for commit 5 is a harmless no-op.
    tracker.complete_wayland_presentation(5, PresentedOutcome::Discarded, &mut out);
    tracker.complete_wayland_presentation(5, PresentedOutcome::Presented(Some(t2)), &mut out);
    assert!(out.is_empty());

    // Case 3: discard_all discards both in-flight re-armed batches and awaiting-commit batches.
    assert!(tracker.push(WaitKind::WaylandPresentation(6), vec![30]).is_empty());
    tracker.rearm_wayland_presentation(7);
    assert!(tracker.push(WaitKind::WaylandPresentation(8), vec![31]).is_empty());
    tracker.complete_wayland_presentation(8, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty());
    tracker.discard_all(&mut out);
    assert_eq!(
        out,
        vec![
            (30, PresentedOutcome::Discarded),
            (31, PresentedOutcome::Discarded),
        ]
    );
    assert!(tracker.is_empty());
}

#[test]
fn tracker_handles_wl_surface_frame_fallback_as_presented_none() {
    let mut tracker = AfterPresentedTracker::default();
    assert!(tracker.push(WaitKind::WaylandFrame(42), vec![9, 10]).is_empty());
    assert!(!tracker.has_pending_wayland_presentation());

    let mut out = Vec::new();
    tracker.complete_wayland_frame(41, &mut out);
    assert!(out.is_empty(), "non-matching callback id must be ignored");

    tracker.complete_wayland_frame(42, &mut out);
    assert_eq!(
        out,
        vec![
            (9, PresentedOutcome::Presented(None)),
            (10, PresentedOutcome::Presented(None)),
        ]
    );
    assert!(tracker.is_empty());
}

#[test]
fn tracker_next_turn_waits_for_new_turn_before_firing_presented_none() {
    let mut tracker = AfterPresentedTracker::default();
    assert!(tracker.push(WaitKind::NextTurn { ready: false }, vec![5]).is_empty());

    let mut out = Vec::new();
    tracker.take_ready_next_turn(&mut out);
    assert!(out.is_empty(), "must not fire during the present's own turn");

    tracker.on_new_turn();
    tracker.take_ready_next_turn(&mut out);
    assert_eq!(out, vec![(5, PresentedOutcome::Presented(None))]);
    assert!(tracker.is_empty());
}

#[test]
fn tracker_discard_all_and_max_pending_eviction_report_discarded() {
    let mut tracker = AfterPresentedTracker::default();
    for i in 1..=(MAX_PENDING as u64) {
        assert!(tracker.push(WaitKind::WaylandPresentation(i), vec![i]).is_empty());
    }
    assert_eq!(tracker.len(), MAX_PENDING);

    // Exceeding MAX_PENDING evicts the oldest batch so callbacks never silently disappear.
    let evicted = tracker.push(WaitKind::WaylandPresentation(999), vec![999]);
    assert_eq!(evicted, vec![1]);
    assert_eq!(tracker.len(), MAX_PENDING);

    let mut out = Vec::new();
    tracker.discard_all(&mut out);
    assert_eq!(out.len(), MAX_PENDING);
    assert!(out.iter().all(|&(_, outcome)| outcome == PresentedOutcome::Discarded));
    assert!(tracker.is_empty());
}

#[test]
fn tracker_drawable_completions_and_clockless_fallback() {
    let at = crate::time::now();
    let mut tracker = AfterPresentedTracker::default();
    assert!(tracker.push(WaitKind::Drawable(7), vec![1]).is_empty());
    assert!(tracker.push(WaitKind::Drawable(8), vec![2]).is_empty());
    assert!(tracker.has_pending_drawable());

    let mut waiting = Vec::new();
    tracker.extend_waiting_drawables(&mut waiting);
    assert_eq!(waiting, vec![7, 8]);

    let mut out = Vec::new();
    tracker.complete_drawable(7, PresentedOutcome::Presented(Some(at)), &mut out);
    assert_eq!(out, vec![(1, PresentedOutcome::Presented(Some(at)))]);
    out.clear();

    tracker.resolve_drawables_without_clock(&mut out);
    assert_eq!(out, vec![(2, PresentedOutcome::Presented(None))]);
    assert!(!tracker.has_pending_drawable());
}

#[test]
fn zero_overhead_when_unused_leaves_tracker_and_queue_empty() {
    let mut tracker = AfterPresentedTracker::default();
    assert!(tracker.push(WaitKind::WaylandPresentation(1), Vec::new()).is_empty());
    assert!(tracker.is_empty());
    assert!(!tracker.has_pending_wayland_presentation());
    assert!(!tracker.has_pending_drawable());
}

#[test]
fn identical_frame_skip_is_bypassed_while_after_presented_is_pending_and_resumes_after_take() {
    let mut rt = Runtime::new(State::default(), view, (40.0, 20.0), Env::default());
    rt.frame(0.0);

    let cfg = surface_config();
    let mut presented = None;
    assert!(Presented::settle_core(&mut presented, rt.core(), &cfg, false, None, true, false));
    let snap = presented.as_ref().expect("resting frame recorded");
    assert!(snap.unchanged(&rt, &cfg, false, None), "ordinary resting frame skips identical redraw");

    // Registering Tx::after_presented without changing any view state must bypass identical-frame skip.
    let stale = rt.update_if(|_, tx| {
        tx.after_presented(|s: &mut State, outcome, _| s.outcomes.push(outcome));
        false
    });
    assert!(stale, "Tx::after_presented must mark the frame stale even when update_if returns false");
    assert!(rt.core().has_pending_after_presented());
    assert!(!rt.core().rests(), "runtime must not rest while after_presented is pending");

    // Rebuild the identical view: unchanged() must return false while after_presented is pending!
    rt.frame(0.0);
    assert!(
        !snap.unchanged(&rt, &cfg, false, None),
        "identical-frame skip must be bypassed when after_presented is pending"
    );
    let mut settled = None;
    assert!(
        !Presented::settle_core(&mut settled, rt.core(), &cfg, false, None, true, false),
        "settle must not go idle while after_presented is still pending"
    );

    // Once the frame takes the pending callbacks to present them, identical-frame skip resumes.
    let taken = rt.core_mut().take_after_presented();
    assert_eq!(taken.len(), 1);
    assert!(!rt.core().has_pending_after_presented());
    assert!(snap.unchanged(&rt, &cfg, false, None), "identical-frame skip resumes once no callback is pending");
}

#[test]
fn metal_skipped_drawable_reports_discarded_not_presented_none() {
    let now = crate::time::now();
    let mut tracker = AfterPresentedTracker::default();
    assert!(tracker.push(WaitKind::Drawable(1), vec![10]).is_empty());
    assert!(tracker.push(WaitKind::Drawable(2), vec![20]).is_empty());

    // Metal presentedTime == 0.0 (skipped drawable) maps to Discarded, distinct from Presented(None).
    let skipped = crate::frame::present_time::metal_presented_outcome(now, 100.0, 0.0);
    assert_eq!(skipped, PresentedOutcome::Discarded);
    assert!(skipped.is_discarded());
    assert!(!skipped.is_presented());
    assert_eq!(skipped.presented_at(), None);

    // Displayed Metal drawable maps to Presented(Some(at)).
    let landed_at = now + std::time::Duration::from_millis(12);
    let displayed = crate::frame::present_time::metal_presented_outcome(now, 100.0, 100.012);
    assert_eq!(displayed, PresentedOutcome::Presented(Some(landed_at)));
    assert!(displayed.is_presented());
    assert_eq!(displayed.presented_at(), Some(landed_at));

    let mut out = Vec::new();
    tracker.complete_drawable(1, skipped, &mut out);
    tracker.complete_drawable(2, displayed, &mut out);
    assert_eq!(
        out,
        vec![
            (10, PresentedOutcome::Discarded),
            (20, PresentedOutcome::Presented(Some(landed_at))),
        ]
    );
    assert!(tracker.is_empty());
}

#[test]
fn tracker_wayland_discard_retry_is_bounded_to_one_per_batch_and_requires_real_present() {
    assert_eq!(MAX_WAYLAND_DISCARD_RETRIES, 1);
    let scanout = crate::time::now() + Duration::from_millis(16);
    let mut tracker = AfterPresentedTracker::default();
    let mut out = Vec::new();

    // Nothing pending -> no retry.
    assert!(!tracker.claim_wayland_discard_retry());

    // Active in-flight sequence -> no retry.
    assert!(tracker.push(WaitKind::WaylandPresentation(1), vec![10]).is_empty());
    assert!(!tracker.claim_wayland_discard_retry());

    // Discarding while a newer sequence is still tracked does NOT claim a retry.
    tracker.rearm_wayland_presentation(2);
    tracker.complete_wayland_presentation(1, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty());
    assert!(tracker.has_in_flight_wayland_presentation());
    assert!(!tracker.claim_wayland_discard_retry());

    // Discarding the last tracked sequence grants exactly ONE retry claim.
    tracker.complete_wayland_presentation(2, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty());
    assert!(tracker.has_pending_wayland_presentation());
    assert!(!tracker.has_in_flight_wayland_presentation());
    assert!(tracker.claim_wayland_discard_retry(), "first discard past last seq gets one retry");
    assert!(!tracker.claim_wayland_discard_retry(), "claiming twice before rearm must not retry again");

    // Re-arm onto the retry commit (seq 3); if that retry commit is ALSO discarded (dark/idle
    // output), retry budget is exhausted and no second retry is granted.
    tracker.rearm_wayland_presentation(3);
    assert!(tracker.has_in_flight_wayland_presentation());
    tracker.complete_wayland_presentation(3, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty(), "discarding retry must not fabricate Presented or Discarded");
    assert!(tracker.has_pending_wayland_presentation());
    assert!(!tracker.has_in_flight_wayland_presentation());
    assert!(!tracker.claim_wayland_discard_retry(), "second discard must stop retrying");

    // Even if a later real commit (seq 4) is also discarded, retries stays capped at 1 per batch.
    tracker.rearm_wayland_presentation(4);
    tracker.complete_wayland_presentation(4, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty());
    assert!(!tracker.claim_wayland_discard_retry());

    // A later real commit (seq 5) that actually presents still completes the waiting callback.
    tracker.rearm_wayland_presentation(5);
    tracker.complete_wayland_presentation(5, PresentedOutcome::Presented(Some(scanout)), &mut out);
    assert_eq!(out, vec![(10, PresentedOutcome::Presented(Some(scanout)))]);
    assert!(tracker.is_empty());
    assert!(!tracker.claim_wayland_discard_retry());
}

#[test]
fn tracker_wayland_discard_retry_waits_for_other_in_flight_batches_and_coalesces() {
    let t1 = crate::time::now() + Duration::from_millis(8);
    let t2 = t1 + Duration::from_millis(8);
    let mut tracker = AfterPresentedTracker::default();
    let mut out = Vec::new();

    // Two distinct batches (seq 1 and seq 2) without pre-rearming seq 1 onto seq 2.
    assert!(tracker.push(WaitKind::WaylandPresentation(1), vec![101]).is_empty());
    assert!(tracker.push(WaitKind::WaylandPresentation(2), vec![102]).is_empty());

    // Discarding seq 1 while seq 2 is still in flight must NOT trigger a redundant retry.
    tracker.complete_wayland_presentation(1, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty());
    assert!(tracker.has_in_flight_wayland_presentation());
    assert!(!tracker.claim_wayland_discard_retry());

    // Once seq 2 presents and leaves batch 101 alone awaiting commit, batch 101 gets its one retry.
    tracker.complete_wayland_presentation(2, PresentedOutcome::Presented(Some(t1)), &mut out);
    assert_eq!(out, vec![(102, PresentedOutcome::Presented(Some(t1)))]);
    out.clear();
    assert!(!tracker.has_in_flight_wayland_presentation());
    assert!(tracker.claim_wayland_discard_retry());
    assert!(!tracker.claim_wayland_discard_retry());

    // A brand-new batch (seq 3) pushed onto a subsequent real draw carries its own single retry
    // while batch 101 keeps its exhausted budget; discarding seq 3 coalesces cleanly and then stops.
    tracker.rearm_wayland_presentation(3);
    assert!(tracker.push(WaitKind::WaylandPresentation(3), vec![103]).is_empty());
    tracker.complete_wayland_presentation(3, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty());
    assert!(tracker.claim_wayland_discard_retry(), "new batch 103 gets its single retry");
    assert!(!tracker.claim_wayland_discard_retry());

    tracker.rearm_wayland_presentation(4);
    tracker.complete_wayland_presentation(4, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty());
    assert!(!tracker.claim_wayland_discard_retry(), "both 101 and 103 have exhausted retries");

    // Both complete together when a later real commit presents.
    tracker.rearm_wayland_presentation(5);
    tracker.complete_wayland_presentation(5, PresentedOutcome::Presented(Some(t2)), &mut out);
    assert_eq!(
        out,
        vec![
            (101, PresentedOutcome::Presented(Some(t2))),
            (103, PresentedOutcome::Presented(Some(t2))),
        ]
    );
    assert!(tracker.is_empty());
}

#[test]
fn tracker_drawable_supersession_carries_forward_and_fires_presented_on_newer_seq() {
    let t2 = crate::time::now() + Duration::from_millis(16);
    let mut tracker = AfterPresentedTracker::default();
    let mut out = Vec::new();

    // Frame 1 arms callback 10 on Drawable(1).
    assert!(tracker.push(WaitKind::Drawable(1), vec![10]).is_empty());
    // Frame 2 supersedes on a live shown window: appends seq 2 (deduplicated) and arms callback 20.
    tracker.rearm_drawable(2);
    tracker.rearm_drawable(2);
    assert!(tracker.push(WaitKind::Drawable(2), vec![20]).is_empty());

    let mut waiting = Vec::new();
    tracker.extend_waiting_drawables(&mut waiting);
    assert_eq!(waiting, vec![1, 2]);

    // Drawable(1) reports presentedTime == 0.0 (Discarded): callback 10 stays armed on seq 2.
    tracker.complete_drawable(1, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty(), "superseded drawable discard must stay armed on newer in-flight seq");
    assert!(tracker.has_pending_drawable());
    waiting.clear();
    tracker.extend_waiting_drawables(&mut waiting);
    assert_eq!(waiting, vec![2]);

    // Drawable(2) scans out with timestamp `t2`: both Frame 1's carried-forward callback 10 and
    // Frame 2's callback 20 receive Presented(Some(t2)).
    tracker.complete_drawable(2, PresentedOutcome::Presented(Some(t2)), &mut out);
    assert_eq!(
        out,
        vec![
            (10, PresentedOutcome::Presented(Some(t2))),
            (20, PresentedOutcome::Presented(Some(t2))),
        ]
    );
    assert!(tracker.is_empty());
    assert!(!tracker.has_pending_drawable());
}

#[test]
fn tracker_drawable_supersession_all_discarded_delivers_discarded_and_early_present_wins() {
    let t1 = crate::time::now() + Duration::from_millis(8);
    let t2 = t1 + Duration::from_millis(16);
    let mut tracker = AfterPresentedTracker::default();
    let mut out = Vec::new();

    // 1. Both seq 1 and superseding seq 2 discard: delivers Discarded cleanly with zero hang/leak.
    assert!(tracker.push(WaitKind::Drawable(1), vec![10]).is_empty());
    tracker.rearm_drawable(2);
    tracker.complete_drawable(1, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty());
    assert!(tracker.has_pending_drawable());
    tracker.complete_drawable(2, PresentedOutcome::Discarded, &mut out);
    assert_eq!(out, vec![(10, PresentedOutcome::Discarded)]);
    assert!(tracker.is_empty());
    out.clear();

    // 2. If seq 3 still scans out before seq 4, callback 30 fires immediately on seq 3 and never
    //    double-fires when seq 4 later completes.
    assert!(tracker.push(WaitKind::Drawable(3), vec![30]).is_empty());
    tracker.rearm_drawable(4);
    tracker.complete_drawable(3, PresentedOutcome::Presented(Some(t1)), &mut out);
    assert_eq!(out, vec![(30, PresentedOutcome::Presented(Some(t1)))]);
    assert!(tracker.is_empty());
    out.clear();
    tracker.complete_drawable(4, PresentedOutcome::Presented(Some(t2)), &mut out);
    assert!(out.is_empty());

    // 3. Hide/close (`discard_all`) while multiple seqs are tracked delivers Discarded cleanly.
    assert!(tracker.push(WaitKind::Drawable(5), vec![50]).is_empty());
    tracker.rearm_drawable(6);
    tracker.discard_all(&mut out);
    assert_eq!(out, vec![(50, PresentedOutcome::Discarded)]);
    assert!(tracker.is_empty());
}

#[test]
fn tracker_surface_replacement_discards_old_generation_waiters_and_isolates_new_surface() {
    let t_new = crate::time::now() + Duration::from_millis(24);
    let mut tracker = AfterPresentedTracker::default();
    let mut out = Vec::new();

    // Surface gen 0 arms callback 10 on Drawable(1) and carries forward onto Drawable(2).
    assert!(tracker.push(WaitKind::Drawable(1), vec![10]).is_empty());
    tracker.rearm_drawable(2);
    assert!(tracker.has_pending_drawable());

    // GPU recovery or same-device surface recreation replaces the surface: old-generation waiters
    // MUST be discarded immediately and can never receive `Presented` from a replacement surface.
    tracker.on_surface_replaced(&mut out);
    assert_eq!(out, vec![(10, PresentedOutcome::Discarded)]);
    assert!(tracker.is_empty());
    assert!(!tracker.has_pending_drawable());
    out.clear();

    // Late completions arriving for old-surface seqs after replacement are ignored.
    tracker.complete_drawable(1, PresentedOutcome::Presented(Some(t_new)), &mut out);
    tracker.complete_drawable(2, PresentedOutcome::Presented(Some(t_new)), &mut out);
    assert!(out.is_empty());

    // A waiter pushed on the replacement surface (gen 1) carries forward and completes normally.
    assert!(tracker.push(WaitKind::Drawable(3), vec![30]).is_empty());
    tracker.rearm_drawable(4);
    tracker.complete_drawable(3, PresentedOutcome::Discarded, &mut out);
    assert!(out.is_empty());
    tracker.complete_drawable(4, PresentedOutcome::Presented(Some(t_new)), &mut out);
    assert_eq!(out, vec![(30, PresentedOutcome::Presented(Some(t_new)))]);
    assert!(tracker.is_empty());
}

#[test]
fn inline_u64s_and_tracker_scratch_roundtrip_without_losing_fifo_order() {
    use super::InlineU64s;
    let mut ids = InlineU64s::new();
    assert!(ids.is_empty());
    assert_eq!(ids.len(), 0);
    ids.push_back(11);
    ids.push_back(22);
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&11) && ids.contains(&22));
    ids.retain(|v| v != 11);
    assert_eq!(ids.len(), 1);
    assert_eq!(ids.pop_front(), Some(22));
    assert!(ids.is_empty());

    // Spill past 2 inline entries into overflow while keeping FIFO order.
    for v in [1u64, 2, 3, 4] {
        ids.push_back(v);
    }
    assert_eq!(ids.len(), 4);
    assert_eq!(ids.pop_front(), Some(1));
    ids.retain(|v| v != 3);
    assert_eq!(ids.into_vec(), vec![2, 4]);

    // Tracker inline push + scratch pool reuse.
    let t = crate::time::now();
    let mut tracker = AfterPresentedTracker::default();
    assert!(tracker.push_inline(WaitKind::Drawable(7), InlineU64s::from_one(42)).is_empty());
    let mut scratch = tracker.take_completed_scratch();
    tracker.complete_drawable(7, PresentedOutcome::Presented(Some(t)), &mut scratch);
    assert_eq!(scratch, vec![(42, PresentedOutcome::Presented(Some(t)))]);
    let cap = scratch.capacity();
    tracker.recycle_completed_scratch(scratch);
    let reused = tracker.take_completed_scratch();
    assert!(reused.is_empty());
    assert!(reused.capacity() >= cap, "pooled completion scratch must retain capacity");
}
