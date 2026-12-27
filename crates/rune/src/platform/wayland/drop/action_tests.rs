//! Tests for Wayland v3 DnD action negotiation: `source_actions`, `DropFeedback` ->
//! `wl_data_offer.set_actions`, `Move` auto-finish, and `Ask` deferred `finish_drop` lifecycle.

use std::borrow::Cow;
use std::path::PathBuf;

use super::machine::{
    self, DND_ACTION_ASK, DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE, Effect, Event,
    MAX_URI_LIST_BYTES, OfferInfo, OfferSet, ReadOutcome, SelectedAction, State, WindowMap,
    drag_operations_from_wayland_mask, wayland_actions_from_feedback,
    wayland_mask_from_drag_operations,
};
use crate::drag_out::{DragOperation, DragOperations};
use crate::el::DropFeedback;
use crate::machine::{Attempt, Seq};
use crate::window::FileStep;
use crate::Mods;

fn step_vec(seq: &mut Seq, state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(seq, state, event).into_iter().collect()
}

fn offer_with_actions(id: u32, version: u32, source_actions: DragOperations, selected: SelectedAction) -> OfferInfo {
    OfferInfo { id, version, has_uri_list: true, text_mime: None, promised_hover_paths: None, source_actions: Some(source_actions), selected_action: selected, mimes: Vec::new(), wants_mimes: false }
}

fn enter_hover(
    seq: &mut Seq,
    state: &mut State,
    offer: OfferInfo,
    uri: &[u8],
) -> Vec<Effect> {
    let _ = step_vec(seq, state, Event::Enter {
        serial: 10,
        surface: 10,
        target: Some(1),
        x: 20.0,
        y: 30.0,
        offer: Some(offer),
    });
    let attempt = seq.current();
    step_vec(seq, state, Event::ReadComplete {
        attempt,
        outcome: ReadOutcome::Bytes(uri.to_vec()),
    })
}

#[test]
fn wayland_action_bitmask_roundtrip_and_feedback_mapping() {
    assert_eq!(drag_operations_from_wayland_mask(DND_ACTION_NONE), DragOperations::NONE);
    assert_eq!(drag_operations_from_wayland_mask(DND_ACTION_COPY), DragOperations::COPY);
    assert_eq!(
        drag_operations_from_wayland_mask(DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK),
        DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK,
    );
    assert_eq!(
        wayland_mask_from_drag_operations(DragOperations::COPY | DragOperations::MOVE | DragOperations::LINK | DragOperations::ASK),
        DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK,
    );

    // Default single-operation feedback.
    assert_eq!(wayland_actions_from_feedback(&DropFeedback::copy()), (DND_ACTION_COPY, DND_ACTION_COPY));
    assert_eq!(wayland_actions_from_feedback(&DropFeedback::move_files()), (DND_ACTION_MOVE, DND_ACTION_MOVE));
    assert_eq!(wayland_actions_from_feedback(&DropFeedback::none()), (DND_ACTION_NONE, DND_ACTION_NONE));
    assert_eq!(wayland_actions_from_feedback(&DropFeedback::link()), (DND_ACTION_NONE, DND_ACTION_NONE));

    // Multi-action feedback with preferred Ask (Rustphin writable folder).
    let writable = DropFeedback::ask().accepts(DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK);
    assert_eq!(
        wayland_actions_from_feedback(&writable),
        (DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK, DND_ACTION_ASK),
    );

    // Constrained to Dolphin's Copy|Move source: preferred Ask drops to None (never invalid_action).
    let dolphin_constrained = writable.constrain(DragOperations::COPY | DragOperations::MOVE);
    assert_eq!(
        wayland_actions_from_feedback(&dolphin_constrained),
        (DND_ACTION_COPY | DND_ACTION_MOVE, DND_ACTION_NONE),
    );

    // Preferred action omitted from accepts mask is sanitized to None rather than violating protocol.
    let mismatched = DropFeedback::ask().accepts(DragOperations::COPY | DragOperations::MOVE);
    assert_eq!(
        wayland_actions_from_feedback(&mismatched),
        (DND_ACTION_COPY | DND_ACTION_MOVE, DND_ACTION_NONE),
    );
}

#[test]
fn source_actions_and_mid_hover_action_updates_flow_through_file_steps() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let mut set = OfferSet::default();
    assert_eq!(set.insert(40, 3), None);
    set.add_mime(40, "text/uri-list");
    set.set_source_actions(40, DragOperations::COPY | DragOperations::MOVE);
    set.set_action(40, SelectedAction::Copy);
    let info = set.take(40).expect("offer");

    let entered = enter_hover(&mut seq, &mut state, info, b"file:///tmp/item.txt\r\n");
    assert_eq!(entered, vec![Effect::EnqueueStep {
        surface: 10,
        token: 1,
        step: FileStep::EnterWith {
            paths: vec![PathBuf::from("/tmp/item.txt")],
            at: (20.0, 30.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY | DragOperations::MOVE,
            operation: Some(DragOperation::Copy),
        },
    }]);

    // Late source_actions update adding Ask emits MoveWith so drop_feedback re-evaluates.
    let all = DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK;
    let updated_src = step_vec(&mut seq, &mut state, Event::OfferSourceActions { offer: 40, actions: all });
    assert_eq!(updated_src, vec![Effect::EnqueueStep {
        surface: 10,
        token: 1,
        step: FileStep::MoveWith {
            at: (20.0, 30.0),
            mods: Mods::default(),
            allowed: all,
            operation: Some(DragOperation::Copy),
        },
    }]);
    // Duplicate source_actions is a no-op.
    assert!(step_vec(&mut seq, &mut state, Event::OfferSourceActions { offer: 40, actions: all }).is_empty());

    // Compositor changes selected action to Move (Shift pressed) -> emits MoveWith with Move.
    let shift_move = step_vec(&mut seq, &mut state, Event::OfferAction { offer: 40, action: SelectedAction::Move });
    assert_eq!(shift_move, vec![Effect::EnqueueStep {
        surface: 10,
        token: 1,
        step: FileStep::MoveWith {
            at: (20.0, 30.0),
            mods: Mods::default(),
            allowed: all,
            operation: Some(DragOperation::Move),
        },
    }]);
    // Duplicate action is a no-op.
    assert!(step_vec(&mut seq, &mut state, Event::OfferAction { offer: 40, action: SelectedAction::Move }).is_empty());
}

#[test]
fn set_feedback_updates_accept_and_set_actions_deduplicates_and_handles_refusal() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let all = DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK;
    let _ = enter_hover(&mut seq, &mut state, offer_with_actions(41, 3, all, SelectedAction::Copy), b"file:///tmp/a\n");

    // Copy/Copy matches initial enter state -> zero redundant wire requests.
    assert!(step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10,
        token: 1,
        accepted: true,
        actions: DND_ACTION_COPY,
        preferred: DND_ACTION_COPY,
        position_gen: 0,
    }).is_empty());

    // Hover writable folder -> sends set_actions(COPY | MOVE | ASK, ASK) + Flush.
    let eff = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10,
        token: 1,
        accepted: true,
        actions: DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK,
        preferred: DND_ACTION_ASK,
        position_gen: 0,
    });
    assert_eq!(eff, vec![
        Effect::SetActions {
            offer: 41,
            actions: DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK,
            preferred: DND_ACTION_ASK,
        },
        Effect::Flush,
    ]);

    // Move over read-only folder (refused) -> sends accept(None) + set_actions(0, 0) + Flush.
    let refuse = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10,
        token: 1,
        accepted: false,
        actions: DND_ACTION_NONE,
        preferred: DND_ACTION_NONE,
        position_gen: 0,
    });
    assert_eq!(refuse, vec![
        Effect::AcceptOffer { offer: 41, serial: 10, mime: None },
        Effect::SetActions { offer: 41, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE },
        Effect::Flush,
    ]);

    // Move back onto writable folder -> re-accepts MIME and restores actions.
    let reaccept = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10,
        token: 1,
        accepted: true,
        actions: DND_ACTION_COPY | DND_ACTION_MOVE,
        preferred: DND_ACTION_MOVE,
        position_gen: 0,
    });
    assert_eq!(reaccept, vec![
        Effect::AcceptOffer { offer: 41, serial: 10, mime: Some(Cow::Borrowed("text/uri-list")) },
        Effect::SetActions { offer: 41, actions: DND_ACTION_COPY | DND_ACTION_MOVE, preferred: DND_ACTION_MOVE },
        Effect::Flush,
    ]);

    // Stale token is ignored.
    assert!(step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10,
        token: 99,
        accepted: false,
        actions: DND_ACTION_NONE,
        preferred: DND_ACTION_NONE,
        position_gen: 0,
    }).is_empty());
}

#[test]
fn move_drop_delivers_and_auto_finishes_when_opted_in_on_v3() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let src = DragOperations::COPY | DragOperations::MOVE;
    let _ = enter_hover(&mut seq, &mut state, offer_with_actions(42, 3, src, SelectedAction::Copy), b"file:///tmp/move.txt\n");

    let _ = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10,
        token: 1,
        accepted: true,
        actions: DND_ACTION_COPY | DND_ACTION_MOVE,
        preferred: DND_ACTION_NONE,
        position_gen: 0,
    });
    let _ = step_vec(&mut seq, &mut state, Event::OfferAction { offer: 42, action: SelectedAction::Move });

    let drop_eff = step_vec(&mut seq, &mut state, Event::Drop);
    assert_eq!(drop_eff, vec![
        Effect::EnqueueStep {
            surface: 10,
            token: 1,
            step: FileStep::DropWith {
                paths: vec![PathBuf::from("/tmp/move.txt")],
                at: (20.0, 30.0),
                mods: Mods::default(),
                allowed: src,
                operation: Some(DragOperation::Move),
            },
        },
        Effect::FinishOffer(42),
        Effect::DestroyOffer(42),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);
}

#[test]
fn ask_drop_holds_offer_alive_across_post_drop_leave_until_finish_ask_commits_or_cancels() {
    let all = DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK;

    // 1. Commit Move from Ask menu: set_actions(Move, Move) -> finish -> destroy -> flush.
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let _ = enter_hover(&mut seq, &mut state, offer_with_actions(50, 3, all, SelectedAction::Ask), b"file:///tmp/a.txt\n");
    let _ = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10,
        token: 1,
        accepted: true,
        actions: DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK,
        preferred: DND_ACTION_ASK,
        position_gen: 0,
    });

    let drop_eff = step_vec(&mut seq, &mut state, Event::Drop);
    assert_eq!(drop_eff, vec![Effect::EnqueueStep {
        surface: 10,
        token: 1,
        step: FileStep::DropWith {
            paths: vec![PathBuf::from("/tmp/a.txt")],
            at: (20.0, 30.0),
            mods: Mods::default(),
            allowed: all,
            operation: Some(DragOperation::Ask),
        },
    }]);
    assert!(matches!(state, State::AwaitingFinish { offer: 50, .. }));

    // Immediate post-drop Leave must NOT cancel or destroy the live Ask offer.
    assert!(step_vec(&mut seq, &mut state, Event::Leave).is_empty());
    assert!(matches!(state, State::AwaitingFinish { offer: 50, .. }));

    let finish_move = step_vec(&mut seq, &mut state, Event::FinishAsk {
        surface: 10,
        token: 1,
        action: Some(DragOperation::Move),
    });
    assert_eq!(finish_move, vec![
        Effect::SetActions { offer: 50, actions: DND_ACTION_MOVE, preferred: DND_ACTION_MOVE },
        Effect::FinishOffer(50),
        Effect::DestroyOffer(50),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);

    // 2. Cancel (None) from Ask menu: destroys without finish().
    let _ = enter_hover(&mut seq, &mut state, offer_with_actions(51, 3, all, SelectedAction::Ask), b"file:///tmp/b.txt\n");
    let _ = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10, token: 1, accepted: true, actions: DND_ACTION_COPY | DND_ACTION_ASK, preferred: DND_ACTION_ASK,
        position_gen: 0,
    });
    let _ = step_vec(&mut seq, &mut state, Event::Drop);
    let cancel_eff = step_vec(&mut seq, &mut state, Event::FinishAsk {
        surface: 10, token: 1, action: None,
    });
    assert_eq!(cancel_eff, vec![Effect::DestroyOffer(51), Effect::Flush]);
    assert_eq!(state, State::Idle);

    // 3. Invalid finish action (Ask, Link, or action not offered by source) cancels safely without invalid_finish.
    for bad in [Some(DragOperation::Ask), Some(DragOperation::Link), Some(DragOperation::Move)] {
        let copy_ask = DragOperations::COPY | DragOperations::ASK;
        let _ = enter_hover(&mut seq, &mut state, offer_with_actions(52, 3, copy_ask, SelectedAction::Ask), b"file:///tmp/c.txt\n");
        let _ = step_vec(&mut seq, &mut state, Event::SetFeedback {
            surface: 10, token: 1, accepted: true, actions: DND_ACTION_COPY | DND_ACTION_ASK, preferred: DND_ACTION_ASK,
            position_gen: 0,
        });
        let _ = step_vec(&mut seq, &mut state, Event::Drop);
        let eff = step_vec(&mut seq, &mut state, Event::FinishAsk { surface: 10, token: 1, action: bad });
        assert_eq!(eff, vec![Effect::DestroyOffer(52), Effect::Flush], "bad action {bad:?} must not finish()");
        assert_eq!(state, State::Idle);
    }
}

#[test]
fn unresolved_ask_offer_auto_cancels_on_window_close_next_drag_or_seat_gone() {
    let all = DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK;
    let mut seq = Seq::default();
    let mut state = State::Idle;

    let arm_ask = |seq: &mut Seq, state: &mut State, offer_id: u32| {
        let _ = enter_hover(seq, state, offer_with_actions(offer_id, 3, all, SelectedAction::Ask), b"file:///tmp/x.txt\n");
        let _ = step_vec(seq, state, Event::SetFeedback {
            surface: 10,
            token: 1,
            accepted: true,
            actions: DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK,
            preferred: DND_ACTION_ASK,
            position_gen: 0,
        });
        let _ = step_vec(seq, state, Event::Drop);
        assert!(matches!(state, State::AwaitingFinish { offer, .. } if *offer == offer_id));
    };

    // Window close (UnregisterWindow) destroys pending Ask offer without finish().
    arm_ask(&mut seq, &mut state, 60);
    assert_eq!(
        step_vec(&mut seq, &mut state, Event::UnregisterWindow { surface: 10, token: 1 }),
        vec![Effect::DestroyOffer(60), Effect::Flush],
    );
    assert_eq!(state, State::Idle);

    // Next drag entering destroys pending Ask offer first, then starts the new drag.
    arm_ask(&mut seq, &mut state, 61);
    let next_attempt = Attempt(seq.current().0 + 1);
    let next = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 20,
        surface: 10,
        target: Some(1),
        x: 5.0,
        y: 5.0,
        offer: Some(offer_with_actions(62, 3, all, SelectedAction::Copy)),
    });
    assert_eq!(next, vec![
        Effect::DestroyOffer(61),
        Effect::Flush,
        Effect::AcceptOffer { offer: 62, serial: 20, mime: Some(Cow::Borrowed("text/uri-list")) },
        Effect::SetActions { offer: 62, actions: DND_ACTION_COPY, preferred: DND_ACTION_COPY },
        Effect::StartRead { offer: 62, mime: Cow::Borrowed("text/uri-list"), max_bytes: MAX_URI_LIST_BYTES, attempt: next_attempt, phase: super::machine::ReadPhase::Enter },
        Effect::Flush,
    ]);

    // Seat removal (Gone) destroys pending Ask offer.
    arm_ask(&mut seq, &mut state, 63);
    assert_eq!(
        step_vec(&mut seq, &mut state, Event::Gone),
        vec![Effect::DestroyOffer(63), Effect::Flush],
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn window_map_coalesces_consecutive_move_with_keeping_latest_action_and_point() {
    let mut map = WindowMap::default();
    let t = map.register(10);
    assert!(map.push(10, t, FileStep::MoveWith {
        at: (1.0, 2.0),
        mods: Mods::default(),
        allowed: DragOperations::COPY | DragOperations::MOVE,
        operation: Some(DragOperation::Copy),
    }));
    assert!(map.push(10, t, FileStep::MoveWith {
        at: (3.0, 4.0),
        mods: Mods { shift: true, ..Mods::default() },
        allowed: DragOperations::COPY | DragOperations::MOVE,
        operation: Some(DragOperation::Move),
    }));
    assert_eq!(map.take(10), vec![FileStep::MoveWith {
        at: (3.0, 4.0),
        mods: Mods { shift: true, ..Mods::default() },
        allowed: DragOperations::COPY | DragOperations::MOVE,
        operation: Some(DragOperation::Move),
    }]);
}