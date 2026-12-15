use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::draw::{
    CoveredCommitGate, covered_commit_gate, present_mode_commits_without_frame_callback,
};
use super::super::frame::{self, Gate, Turn};
use super::super::sizing::{WaylandResize, WaylandResizeEvent};
use super::super::{Overlay, OverlayHandle, OverlaySpec};
use super::{CommittedOutcome, MAX_PENDING};
use crate::frame::after_presented::WaitKind;
use crate::{AppSpec, Cx, El, PresentedOutcome, el};

#[derive(Default)]
struct State {
    value: u32,
    outcomes: Vec<(&'static str, CommittedOutcome)>,
    presented: Vec<(&'static str, PresentedOutcome)>,
    requeue_count: usize,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let _ = s.value;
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
        Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }),
        noop.clone(),
        noop,
        Default::default(),
    );
    wakes.store(0, Ordering::Relaxed);
    overlay.rt.frame(0.0);
    (overlay, handle, wakes)
}

fn mark_committed_clean(overlay: &mut Overlay<State>, wakes: &AtomicUsize) {
    overlay.mark_shown_for_test();
    overlay.rt.frame(0.0);
    overlay.test_presented_once = true;
    overlay.test_layer_can_present = Some(true);
    overlay.dirty = false;
    overlay.idle = true;
    overlay.runtime_idle = true;
    wakes.store(0, Ordering::Relaxed);
}

#[test]
fn outcome_helpers_and_hidden_queue_resolve_not_committed_immediately() {
    assert!(CommittedOutcome::Committed.is_committed());
    assert!(!CommittedOutcome::Committed.is_not_committed());
    assert!(CommittedOutcome::NotCommitted.is_not_committed());
    assert!(!CommittedOutcome::NotCommitted.is_committed());

    let (mut overlay, handle, wakes) = make_overlay();
    assert!(!overlay.presence.drawing());

    handle.after_committed(|s, outcome, _| s.outcomes.push(("hidden", outcome)));
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    overlay.sync_after_committed();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("hidden", CommittedOutcome::NotCommitted)]
    );
    assert!(overlay.after_committed.is_empty());
}

#[test]
fn already_committed_clean_state_delivers_next_turn_without_redraw_and_promotes_on_update() {
    // 1. Already clean and committed: next turn delivers Committed without setting `dirty`.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    assert!(overlay.is_current_state_committed());

    handle.after_committed(|s, outcome, _| s.outcomes.push(("clean", outcome)));
    wakes.store(0, Ordering::Relaxed);
    overlay.sync_after_committed();
    assert!(!overlay.dirty, "already-current callback must not force a redraw");
    assert!(overlay.after_committed.has_pending_next_turn());
    assert!(!overlay.after_committed.has_waiting_commit());
    assert_eq!(wakes.load(Ordering::Relaxed), 1, "must wake loop for next-turn delivery");

    // Same turn: not delivered yet.
    overlay.poll_after_committed();
    assert!(overlay.rt.state.outcomes.is_empty());

    // Same turn before delivery: still zero redraw scheduled.
    assert!(!overlay.dirty, "already-current batch must stay clean until delivery");

    // Next turn arrives while still clean: delivers Committed once; mutating `&mut T` inside
    // the callback marks runtime stale so a subsequent `after_committed` waits for commit
    // rather than falsely reporting `Committed` against uncommitted state.
    overlay.after_committed_new_turn();
    overlay.poll_after_committed();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("clean", CommittedOutcome::Committed)]
    );
    assert!(overlay.after_committed.is_empty());
    assert!(!overlay.after_committed.has_pending_next_turn());

    // Mutating state inside an `after_committed` callback must force a subsequent
    // `after_committed` into `WaitingCommit` instead of returning `Committed` prematurely.
    mark_committed_clean(&mut overlay, &wakes);
    overlay.rt.state.outcomes.clear();
    handle.after_committed(|s, outcome, _| {
        s.value = 7;
        s.outcomes.push(("mutator", outcome));
    });
    overlay.sync_after_committed();
    assert!(!overlay.dirty, "AlreadyCurrentNextTurn schedules zero redraw before delivery");
    overlay.after_committed_new_turn();
    overlay.poll_after_committed();
    assert_eq!(overlay.rt.state.value, 7);
    assert!(overlay.rt.core().stale(), "state mutation inside callback must mark runtime stale");
    assert!(!overlay.is_current_state_committed());

    handle.after_committed(|s, outcome, _| s.outcomes.push(("after_mutate", outcome)));
    overlay.sync_after_committed();
    assert!(
        overlay.after_committed.has_waiting_commit(),
        "subsequent after_committed after state mutation must wait for commit"
    );
    assert!(!overlay.after_committed.has_pending_next_turn());

    // Complete the waiting commit for `after_mutate` before testing promotion on a fresh overlay.
    overlay.rt.frame(0.0);
    overlay.dirty = false;
    overlay.note_overlay_committed(false, true);
    overlay.after_committed_new_turn();
    overlay.poll_after_committed();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![
            ("mutator", CommittedOutcome::Committed),
            ("after_mutate", CommittedOutcome::Committed),
        ]
    );
    assert!(overlay.after_committed.is_empty());

    // 2. If `update` mutates `&mut T` before delivery, `AlreadyCurrentNextTurn` promotes to
    //    `WaitingCommit` so `Committed` never fires ahead of the committed buffer.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    handle.after_committed(|s, outcome, _| s.outcomes.push(("promoted", outcome)));
    overlay.sync_after_committed();
    assert!(overlay.after_committed.has_pending_next_turn());

    // New turn starts, then an update dirties state before `poll_after_committed` delivers.
    overlay.after_committed_new_turn();
    overlay.rt.update(|s, _| s.value = 42);
    overlay.dirty = true;
    overlay.poll_after_committed();
    assert!(
        overlay.rt.state.outcomes.is_empty(),
        "dirty update before delivery must promote AlreadyCurrentNextTurn -> WaitingCommit"
    );
    assert!(overlay.after_committed.has_waiting_commit());
    assert!(!overlay.after_committed.has_pending_next_turn());

    // Once the updated frame commits, next turn delivers `Committed`.
    overlay.rt.frame(0.0);
    overlay.dirty = false;
    overlay.note_overlay_committed(false, true);
    assert!(!overlay.after_committed.has_waiting_commit());
    assert!(overlay.after_committed.has_pending_next_turn());
    overlay.poll_after_committed();
    assert!(overlay.rt.state.outcomes.is_empty());

    overlay.after_committed_new_turn();
    overlay.poll_after_committed();
    assert_eq!(overlay.rt.state.value, 42);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("promoted", CommittedOutcome::Committed)]
    );
    assert!(overlay.after_committed.is_empty());
}

#[test]
fn same_batch_callback_mutation_promotes_remaining_callbacks_to_waiting_commit() {
    // Two callbacks queued in the same ready batch: callback #1 mutates state via `rt.update`,
    // so callback #2 must NOT fire `Committed` on the same turn; it promotes to `WaitingCommit`
    // until the new state actually commits.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);

    handle.after_committed(|s, outcome, _| {
        s.value = 123;
        s.outcomes.push(("cb1", outcome));
    });
    handle.after_committed(|s, outcome, _| {
        assert_eq!(s.value, 123);
        s.outcomes.push(("cb2", outcome));
    });
    overlay.sync_after_committed();
    assert!(overlay.after_committed.has_pending_next_turn());
    assert!(!overlay.after_committed.has_waiting_commit());

    overlay.after_committed_new_turn();
    overlay.poll_after_committed();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("cb1", CommittedOutcome::Committed)],
        "cb2 must not fire Committed before cb1's state mutation is committed"
    );
    assert!(overlay.after_committed.has_waiting_commit());
    assert!(!overlay.after_committed.has_pending_next_turn());

    // Once cb1's mutated state commits, next turn delivers cb2 with `Committed`.
    overlay.rt.frame(0.0);
    overlay.dirty = false;
    overlay.note_overlay_committed(false, true);
    overlay.after_committed_new_turn();
    overlay.poll_after_committed();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![
            ("cb1", CommittedOutcome::Committed),
            ("cb2", CommittedOutcome::Committed),
        ]
    );
    assert!(overlay.after_committed.is_empty());

    // If cb1 in a same-batch pair closes/hides the overlay, cb2 resolves with `NotCommitted`.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    handle.after_committed(|s, outcome, tx| {
        s.outcomes.push(("closer", outcome));
        tx.close_window();
    });
    handle.after_committed(|s, outcome, _| {
        s.outcomes.push(("after_close", outcome));
    });
    overlay.sync_after_committed();
    overlay.after_committed_new_turn();
    overlay.poll_after_committed();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![
            ("closer", CommittedOutcome::Committed),
            ("after_close", CommittedOutcome::NotCommitted),
        ]
    );
    assert!(!overlay.presence.drawing());
    assert!(overlay.after_committed.is_empty());
}

#[test]
fn intervening_update_promotes_committed_next_turn_while_animation_still_delivers() {
    // 1. An intervening update landing between GPU commit (CommittedNextTurn) and next-turn
    //    delivery must promote back to WaitingCommit so Committed never fires while &mut T holds
    //    newer uncommitted state.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    overlay.rt.update(|s, _| s.value = 1);
    overlay.dirty = true;

    handle.after_committed(|s, outcome, _| s.outcomes.push(("intervening", outcome)));
    overlay.sync_after_committed();
    assert!(overlay.after_committed.has_waiting_commit());

    // Frame 1 commits state v1 -> moves to CommittedNextTurn.
    overlay.rt.frame(0.0);
    overlay.dirty = false;
    overlay.note_overlay_committed(false, true);
    assert!(overlay.after_committed.has_pending_next_turn());
    assert!(!overlay.after_committed.has_waiting_commit());

    // Next turn starts, then state v2 arrives before poll_after_committed delivers.
    overlay.after_committed_new_turn();
    overlay.rt.update(|s, _| s.value = 2);
    overlay.dirty = true;
    overlay.poll_after_committed();
    assert!(
        overlay.rt.state.outcomes.is_empty(),
        "intervening update must promote CommittedNextTurn -> WaitingCommit"
    );
    assert!(overlay.after_committed.has_waiting_commit());
    assert!(!overlay.after_committed.has_pending_next_turn());

    // Frame 2 commits state v2 -> next turn delivers Committed with &mut T matching v2.
    overlay.rt.frame(0.0);
    overlay.dirty = false;
    overlay.note_overlay_committed(false, true);
    overlay.after_committed_new_turn();
    overlay.poll_after_committed();
    assert_eq!(overlay.rt.state.value, 2);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("intervening", CommittedOutcome::Committed)]
    );

    // 2. Steady-state animation (!idle, !dirty, !stale) must NOT starve CommittedNextTurn delivery.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    overlay.idle = false;
    handle.after_committed(|s, outcome, _| s.outcomes.push(("animating", outcome)));
    overlay.sync_after_committed();
    assert!(overlay.after_committed.has_waiting_commit());

    overlay.note_overlay_committed(false, true);
    overlay.after_committed_new_turn();
    overlay.poll_after_committed();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("animating", CommittedOutcome::Committed)]
    );
    assert!(overlay.after_committed.is_empty());
}

#[test]
fn headless_rejection_delivers_not_committed_and_ignores_late_callbacks() {
    let app = AppSpec::new("hud", (40.0, 20.0), State::default, view);
    let spec = OverlaySpec::new("hud", app.size, view);
    let (host, handle) = super::super::OverlayHost::new(
        spec,
        State::default(),
        &app,
        super::super::AppOverlayDefaults::default(),
    );
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    handle.after_committed(move |_, outcome, _| {
        seen_cb.lock().unwrap().push(outcome);
    });

    host.reject_headless("duplicate overlay key".into());
    assert_eq!(
        *seen.lock().unwrap(),
        vec![CommittedOutcome::NotCommitted],
        "reject_headless must deliver NotCommitted instead of dropping queued callbacks"
    );

    let seen_late = Arc::clone(&seen);
    handle.after_committed(move |_, outcome, _| {
        seen_late.lock().unwrap().push(outcome);
    });
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn covered_wayland_mailbox_and_immediate_commit_once_without_spinning_wants_more() {
    for mode in [rune_gpu::PresentMode::Mailbox, rune_gpu::PresentMode::Immediate] {
        assert!(present_mode_commits_without_frame_callback(mode));

        let (mut overlay, handle, wakes) = make_overlay();
        mark_committed_clean(&mut overlay, &wakes);
        overlay.layer_frame_pending = true;
        overlay.test_present_mode = Some(mode);
        overlay.dirty = true;
        overlay.idle = false;
        assert!(overlay.awaiting_layer_frame());
        assert!(overlay.can_commit_past_layer_frame());

        handle.after_committed(|s, outcome, _| s.outcomes.push(("covered", outcome)));
        overlay.sync_after_committed();
        assert!(overlay.after_committed.has_waiting_commit());

        // Covered `Mailbox`/`Immediate` with `WaitingCommit` bypasses `Turn::AwaitingFrame` once.
        let decision = covered_commit_gate(
            false,
            overlay.after_committed.has_waiting_commit(),
            overlay.has_pending_layer(),
            overlay.wayland_resize.is_pending(),
            overlay.awaiting_layer_frame(),
            overlay.can_commit_past_layer_frame(),
        );
        assert_eq!(decision, CoveredCommitGate::CommitPastFrame);

        let bypass_turn = frame::turn(
            Gate {
                prewarm: false,
                occluded: false,
                awaiting_frame: false,
                dirty: true,
                idle: overlay.idle,
                retry: None,
                missed_this_turn: false,
                held: overlay.frame_hold.is_holding(),
            },
            crate::time::now,
        );
        assert_eq!(bypass_turn, Turn::Draw);

        // Prewarm frames never consume or fail `WaitingCommit`.
        overlay.note_overlay_committed(true, true);
        assert!(overlay.after_committed.has_waiting_commit());

        // Visible commit finishes (matching real `submit_and_present` + `settle` clearing `dirty`):
        // moves to `CommittedNextTurn`, while `wants_more` remains false so covered animations do
        // not spin `ControlFlow::Poll`.
        overlay.rt.frame(0.0);
        overlay.dirty = false;
        overlay.note_overlay_committed(false, true);
        assert!(!overlay.after_committed.has_waiting_commit());
        assert!(overlay.after_committed.has_pending_next_turn());
        assert!(
            !frame::wants_more(false, overlay.awaiting_layer_frame()),
            "covered surface awaiting wl_surface.frame must not keep wants_more alive"
        );

        // Next turn delivers `Committed`, then subsequent turns skip at `Turn::AwaitingFrame`.
        overlay.after_committed_new_turn();
        overlay.poll_after_committed();
        assert_eq!(
            overlay.rt.state.outcomes,
            vec![("covered", CommittedOutcome::Committed)]
        );
        assert!(!overlay.after_committed.has_pending_next_turn());

        let after_turn = frame::turn(
            Gate {
                prewarm: false,
                occluded: false,
                awaiting_frame: overlay.awaiting_layer_frame(),
                dirty: true,
                idle: false,
                retry: None,
                missed_this_turn: false,
                held: false,
            },
            crate::time::now,
        );
        assert_eq!(after_turn, Turn::AwaitingFrame);
    }

    // Pending initial configure or pending Wayland resize stays in `Normal` (keeps waiting).
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    overlay.layer_frame_pending = true;
    overlay.test_present_mode = Some(rune_gpu::PresentMode::Mailbox);
    let _ = overlay.wayland_resize.step(WaylandResizeEvent::RequestResize((120, 60)));
    assert!(matches!(overlay.wayland_resize, WaylandResize::PendingConfigure { .. }));
    handle.after_committed(|s, outcome, _| s.outcomes.push(("resize", outcome)));
    overlay.sync_after_committed();
    assert!(overlay.after_committed.has_waiting_commit());
    assert_eq!(
        covered_commit_gate(
            false,
            overlay.after_committed.has_waiting_commit(),
            overlay.has_pending_layer(),
            overlay.wayland_resize.is_pending(),
            overlay.awaiting_layer_frame(),
            overlay.can_commit_past_layer_frame(),
        ),
        CoveredCommitGate::Normal
    );
}

#[test]
fn covered_wayland_blocking_modes_and_unpresentable_layer_resolve_not_committed_immediately() {
    for mode in [
        rune_gpu::PresentMode::Fifo,
        rune_gpu::PresentMode::AutoVsync,
        rune_gpu::PresentMode::FifoRelaxed,
        rune_gpu::PresentMode::AutoNoVsync,
    ] {
        assert!(
            !present_mode_commits_without_frame_callback(mode),
            "{mode:?} can block on wl_surface.frame and must not bypass Turn::AwaitingFrame"
        );

        let (mut overlay, handle, wakes) = make_overlay();
        mark_committed_clean(&mut overlay, &wakes);
        overlay.layer_frame_pending = true;
        overlay.test_present_mode = Some(mode);
        overlay.dirty = true;

        handle.after_committed(|s, outcome, _| s.outcomes.push(("blocking", outcome)));
        overlay.sync_after_committed();
        assert!(overlay.after_committed.has_waiting_commit());
        assert!(!overlay.can_commit_past_layer_frame());
        assert_eq!(
            covered_commit_gate(
                false,
                overlay.after_committed.has_waiting_commit(),
                overlay.has_pending_layer(),
                overlay.wayland_resize.is_pending(),
                overlay.awaiting_layer_frame(),
                overlay.can_commit_past_layer_frame(),
            ),
            CoveredCommitGate::FailNotCommitted
        );

        overlay.fail_waiting_after_committed();
        assert_eq!(
            overlay.rt.state.outcomes,
            vec![("blocking", CommittedOutcome::NotCommitted)]
        );
        assert!(overlay.after_committed.is_empty());
    }

    // Even on `Mailbox`, `!layer.can_present()` must not commit past frame.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    overlay.layer_frame_pending = true;
    overlay.test_present_mode = Some(rune_gpu::PresentMode::Mailbox);
    overlay.test_layer_can_present = Some(false);
    overlay.dirty = true;
    handle.after_committed(|s, outcome, _| s.outcomes.push(("no_present", outcome)));
    overlay.sync_after_committed();
    assert!(!overlay.can_commit_past_layer_frame());
    assert_eq!(
        covered_commit_gate(
            false,
            overlay.after_committed.has_waiting_commit(),
            overlay.has_pending_layer(),
            overlay.wayland_resize.is_pending(),
            overlay.awaiting_layer_frame(),
            overlay.can_commit_past_layer_frame(),
        ),
        CoveredCommitGate::FailNotCommitted
    );

    // `acquire_missed` with `Occluded` or (`awaiting_layer_frame` && `Timeout`) resolves `NotCommitted`.
    overlay.acquire_missed(crate::window::Missed::Timeout, false, false, true);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("no_present", CommittedOutcome::NotCommitted)]
    );

    overlay.rt.state.outcomes.clear();
    overlay.layer_frame_pending = false;
    overlay.dirty = true;
    handle.after_committed(|s, outcome, _| s.outcomes.push(("occluded", outcome)));
    overlay.sync_after_committed();
    assert!(overlay.after_committed.has_waiting_commit());
    overlay.acquire_missed(crate::window::Missed::Occluded, false, false, true);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("occluded", CommittedOutcome::NotCommitted)]
    );
}

#[test]
fn lifecycle_teardown_and_bounded_requeue_during_close_host_resolve_not_committed() {
    // 1. `hide()` resolves pending `WaitingCommit` with `NotCommitted`.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    overlay.dirty = true;
    handle.after_committed(|s, outcome, _| s.outcomes.push(("hide", outcome)));
    overlay.sync_after_committed();
    assert!(overlay.after_committed.has_waiting_commit());
    overlay.hide();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("hide", CommittedOutcome::NotCommitted)]
    );
    assert!(overlay.after_committed.is_empty());

    // 2. `layer_closed()` resolves pending `WaitingCommit` with `NotCommitted`.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    overlay.dirty = true;
    handle.after_committed(|s, outcome, _| s.outcomes.push(("layer_closed", outcome)));
    overlay.sync_after_committed();
    overlay.layer_closed(None);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("layer_closed", CommittedOutcome::NotCommitted)]
    );
    assert!(overlay.after_committed.is_empty());

    // 3. `layer_output_gone()` resolves pending `WaitingCommit` with `NotCommitted`.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    overlay.dirty = true;
    handle.after_committed(|s, outcome, _| s.outcomes.push(("layer_output_gone", outcome)));
    overlay.sync_after_committed();
    overlay.layer_output_gone();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("layer_output_gone", CommittedOutcome::NotCommitted)]
    );
    assert!(overlay.after_committed.is_empty());

    // 4. `PrepareOutcome::OutputGone` resolves pending `WaitingCommit` with `NotCommitted`.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    overlay.dirty = true;
    handle.after_committed(|s, outcome, _| s.outcomes.push(("output_gone", outcome)));
    overlay.sync_after_committed();
    overlay.finish_prepare_output_gone(true);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("output_gone", CommittedOutcome::NotCommitted)]
    );
    assert!(overlay.after_committed.is_empty());

    // 5. `handle.close()` preserves pre-close callbacks for `close_host()` to deliver `NotCommitted`,
    //    ignores late calls after `close()`, and bounds re-queueing from inside a `NotCommitted` callback.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    let handle_for_cb = handle.clone();
    handle.after_committed(move |s, outcome, _| {
        s.outcomes.push(("pre_close", outcome));
        s.requeue_count += 1;
        // Re-queueing during close_host must be rejected and never loop.
        handle_for_cb.after_committed(|s, o, _| {
            s.outcomes.push(("requeued", o));
            s.requeue_count += 1;
        });
    });
    handle.close();
    wakes.store(0, Ordering::Relaxed);
    handle.after_committed(|s, outcome, _| s.outcomes.push(("late", outcome)));
    assert_eq!(wakes.load(Ordering::Relaxed), 0, "late call after close must not wake");

    overlay.close_host();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("pre_close", CommittedOutcome::NotCommitted)]
    );
    assert_eq!(overlay.rt.state.requeue_count, 1);
    assert!(overlay.after_committed.is_empty());

    // 6. Bounded queue eviction at `MAX_PENDING` resolves oldest batch with `NotCommitted`.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    overlay.dirty = true;
    for i in 0..=MAX_PENDING {
        let tag = if i == 0 { "oldest" } else { "later" };
        handle.after_committed(move |s, outcome, _| s.outcomes.push((tag, outcome)));
        overlay.sync_after_committed();
    }
    assert_eq!(overlay.after_committed.len(), MAX_PENDING);
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("oldest", CommittedOutcome::NotCommitted)]
    );

    // 7. Callback calling `tx.close_window()` hides the overlay immediately.
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);
    handle.after_committed(|s, outcome, tx| {
        s.outcomes.push(("closer", outcome));
        tx.close_window();
    });
    overlay.sync_after_committed();
    overlay.after_committed_new_turn();
    overlay.poll_after_committed();
    assert_eq!(
        overlay.rt.state.outcomes,
        vec![("closer", CommittedOutcome::Committed)]
    );
    assert!(!overlay.presence.drawing(), "tx.close_window() from after_committed must hide");
}

#[test]
fn superseding_covered_commit_rearms_wayland_frame_fallback_after_presented() {
    let (mut overlay, handle, wakes) = make_overlay();
    mark_committed_clean(&mut overlay, &wakes);

    // Frame 1 registers `after_presented` using Wayland `wl_surface.frame` fallback (id 10).
    handle.after_presented(|s, outcome, _| s.presented.push(("frame1", outcome)));
    overlay.sync_after_presented();
    let ids = overlay.rt.core_mut().take_after_presented();
    assert_eq!(ids.len(), 1);
    overlay.record_overlay_presented(ids, Some(WaitKind::WaylandFrame(10)));

    // Covered commit replaces the outstanding `wl_surface.frame` object with id 11 and re-arms.
    overlay.after_presented.rearm_wayland_frame(11);

    // Destroyed frame 10 can never complete the re-armed batch.
    overlay.on_layer_frames_done(&[10]);
    assert!(overlay.rt.state.presented.is_empty());
    assert!(!overlay.after_presented.is_empty());

    // Once the compositor uncovers the surface and fires `done` for frame 11, the earlier
    // `after_presented` batch completes with `Presented(None)` rather than stranding.
    overlay.on_layer_frames_done(&[11]);
    assert_eq!(
        overlay.rt.state.presented,
        vec![("frame1", PresentedOutcome::Presented(None))]
    );
    assert!(overlay.after_presented.is_empty());
}