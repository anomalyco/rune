use super::*;
use crate::app_drag::alloc_drag_id;

fn step_vec(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

fn start_v3(state: &mut State, drag_id: AppDragId) -> (String, Vec<Effect>) {
    let mime = private_mime(42, 0xbeef, drag_id);
    let effects = step_vec(
        state,
        Event::Start {
            drag_id,
            mime: mime.clone(),
            seat: 1,
            origin_surface: 10,
            origin_token: 100,
            serial: 7,
            manager_version: 3,
            external_actions: None,
        },
    );
    (mime, effects)
}

#[test]
fn private_mime_uses_rfc2045_token_chars_and_varies_across_inputs() {
    let d1 = alloc_drag_id();
    let d2 = alloc_drag_id();
    let m1 = private_mime(100, 0x1234, d1);
    let m2 = private_mime(101, 0x1234, d1);
    let m3 = private_mime(100, 0x5678, d1);
    let m4 = private_mime(100, 0x1234, d2);
    assert!(m1.starts_with(APP_DRAG_MIME_PREFIX));
    assert_ne!(m1, m2);
    assert_ne!(m1, m3);
    assert_ne!(m1, m4);
    for ch in m1.chars() {
        assert!(
            ch.is_ascii_alphanumeric() || matches!(ch, '/' | '-'),
            "unexpected MIME char {ch:?} in {m1}"
        );
    }
    let live_a = next_private_mime(d1);
    let live_b = next_private_mime(d1);
    assert_ne!(live_a, live_b);
}

#[test]
fn start_is_idempotent_for_same_id_and_replaces_prior_session() {
    let mut state = State::Idle;
    let d1 = alloc_drag_id();
    let (m1, effects) = start_v3(&mut state, d1);
    assert_eq!(
        effects,
        vec![
            Effect::StartDrag {
                drag_id: d1,
                seat: 1,
                origin_surface: 10,
                serial: 7,
                mime: m1.clone(),
                actions_mask: Some(APP_DRAG_ACTIONS),
            },
            Effect::Flush,
        ]
    );
    assert!(state.is_active());
    assert!(state.matches_offer(std::slice::from_ref(&m1)));
    assert!(!state.matches_offer(&[format!("{APP_DRAG_MIME_PREFIX}other")]));

    // Repeating Start for the same drag_id is a no-op.
    assert!(
        step_vec(
            &mut state,
            Event::Start {
                drag_id: d1,
                mime: m1.clone(),
                seat: 1,
                origin_surface: 10,
                origin_token: 100,
                serial: 8,
                manager_version: 3,
                external_actions: None,
            },
        )
        .is_empty()
    );

    // Hovering target B when a brand-new drag d2 starts tears down d1 cleanly.
    let _enter = step_vec(
        &mut state,
        Event::OfferEnter {
            seat: 1,
            offer: 50,
            version: 3,
            serial: 9,
            surface: 20,
            target: Some(200),
            x: 12.0,
            y: 24.0,
            selected_action: SelectedAction::Move,
        },
    );
    let d2 = alloc_drag_id();
    let m2 = private_mime(42, 0xcafe, d2);
    let replace = step_vec(
        &mut state,
        Event::Start {
            drag_id: d2,
            mime: m2.clone(),
            seat: 1,
            origin_surface: 10,
            origin_token: 100,
            serial: 11,
            manager_version: 2,
            external_actions: None,
        },
    );
    assert_eq!(
        replace,
        vec![
            Effect::EnqueueStep {
                surface: 20,
                token: 200,
                step: AppDragStep::Leave { drag_id: d1 },
            },
            Effect::DestroyOffer(50),
            Effect::DestroySource(d1),
            Effect::StartDrag {
                drag_id: d2,
                seat: 1,
                origin_surface: 10,
                serial: 11,
                mime: m2,
                actions_mask: None,
            },
            Effect::Flush,
        ]
    );
}

#[test]
fn cross_window_v3_hover_motion_drop_and_finish() {
    let mut state = State::Idle;
    let d1 = alloc_drag_id();
    let (mime, _) = start_v3(&mut state, d1);

    // Enter origin window A.
    let enter_a = step_vec(
        &mut state,
        Event::OfferEnter {
            seat: 1,
            offer: 50,
            version: 3,
            serial: 10,
            surface: 10,
            target: Some(100),
            x: 5.0,
            y: 6.0,
            selected_action: SelectedAction::None,
        },
    );
    assert_eq!(
        enter_a,
        vec![
            Effect::AcceptOffer { offer: 50, serial: 10, mime: Some(mime.clone()) },
            Effect::SetActions {
                offer: 50,
                actions: APP_DRAG_ACTIONS,
                preferred: APP_DRAG_PREFERRED_ACTION,
            },
            Effect::EnqueueStep {
                surface: 10,
                token: 100,
                step: AppDragStep::Hover { drag_id: d1, at: (5.0, 6.0) },
            },
            Effect::Flush,
        ]
    );
    assert!(state.owns_seat_offer(1));
    assert!(state.owns_offer(50));

    // Leave A, enter remote window B.
    assert_eq!(
        step_vec(&mut state, Event::OfferLeave { seat: 1 }),
        vec![
            Effect::EnqueueStep {
                surface: 10,
                token: 100,
                step: AppDragStep::Leave { drag_id: d1 },
            },
            Effect::DestroyOffer(50),
            Effect::Flush,
        ]
    );
    assert!(!state.owns_seat_offer(1));

    let enter_b = step_vec(
        &mut state,
        Event::OfferEnter {
            seat: 1,
            offer: 51,
            version: 3,
            serial: 11,
            surface: 20,
            target: Some(200),
            x: 30.0,
            y: 40.0,
            selected_action: SelectedAction::None,
        },
    );
    assert_eq!(enter_b.len(), 4);
    assert!(
        step_vec(
            &mut state,
            Event::OfferAction { offer: 51, action: SelectedAction::Move },
        )
        .is_empty()
    );
    assert_eq!(
        step_vec(&mut state, Event::OfferMotion { seat: 1, x: 45.5, y: 55.25 }),
        vec![Effect::EnqueueStep {
            surface: 20,
            token: 200,
            step: AppDragStep::Hover { drag_id: d1, at: (45.5, 55.25) },
        }]
    );

    // Drop on window B -> finishes v3 offer with Move action, transitions to Dropped.
    assert_eq!(
        step_vec(&mut state, Event::OfferDrop { seat: 1 }),
        vec![
            Effect::EnqueueStep {
                surface: 20,
                token: 200,
                step: AppDragStep::Drop { drag_id: d1, at: (45.5, 55.25) },
            },
            Effect::FinishOffer(51),
            Effect::DestroyOffer(51),
            Effect::Flush,
        ]
    );
    assert!(!state.is_active());
    assert!(matches!(state, State::Dropped(d) if d.drag_id == d1));

    // Local sync(None) while Dropped waits cleanly for dnd_finished.
    assert!(step_vec(&mut state, Event::CancelLocal { active_id: None }).is_empty());

    // SourceFinished destroys wl_data_source without emitting End.
    assert_eq!(
        step_vec(&mut state, Event::SourceFinished { drag_id: d1 }),
        vec![Effect::DestroySource(d1), Effect::Flush]
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn v3_drop_without_final_action_skips_finish_to_avoid_protocol_error() {
    for action in [SelectedAction::None, SelectedAction::Ask] {
        let mut state = State::Idle;
        let d1 = alloc_drag_id();
        let _ = start_v3(&mut state, d1);
        let _ = step_vec(
            &mut state,
            Event::OfferEnter {
                seat: 1,
                offer: 60,
                version: 3,
                serial: 2,
                surface: 20,
                target: Some(200),
                x: 10.0,
                y: 10.0,
                selected_action: action,
            },
        );
        let drop_effects = step_vec(&mut state, Event::OfferDrop { seat: 1 });
        assert_eq!(
            drop_effects,
            vec![
                Effect::EnqueueStep {
                    surface: 20,
                    token: 200,
                    step: AppDragStep::Drop { drag_id: d1, at: (10.0, 10.0) },
                },
                Effect::DestroyOffer(60),
                Effect::Flush,
            ]
        );
        // Subsequent cancelled after un-finished drop destroys source without End.
        assert_eq!(
            step_vec(&mut state, Event::SourceCancelled { drag_id: d1 }),
            vec![Effect::DestroySource(d1), Effect::Flush]
        );
        assert_eq!(state, State::Idle);
    }
}

#[test]
fn v2_drop_destroys_source_immediately_and_never_sends_set_actions_or_finish() {
    let mut state = State::Idle;
    let d1 = alloc_drag_id();
    let mime = private_mime(42, 1, d1);
    let _ = step_vec(
        &mut state,
        Event::Start {
            drag_id: d1,
            mime: mime.clone(),
            seat: 1,
            origin_surface: 10,
            origin_token: 100,
            serial: 3,
            manager_version: 2,
            external_actions: None,
        },
    );
    let enter = step_vec(
        &mut state,
        Event::OfferEnter {
            seat: 1,
            offer: 70,
            version: 2,
            serial: 4,
            surface: 20,
            target: Some(200),
            x: 8.0,
            y: 9.0,
            selected_action: SelectedAction::None,
        },
    );
    assert_eq!(
        enter,
        vec![
            Effect::AcceptOffer { offer: 70, serial: 4, mime: Some(mime) },
            Effect::EnqueueStep {
                surface: 20,
                token: 200,
                step: AppDragStep::Hover { drag_id: d1, at: (8.0, 9.0) },
            },
            Effect::Flush,
        ]
    );
    let drop_effects = step_vec(&mut state, Event::OfferDrop { seat: 1 });
    assert_eq!(
        drop_effects,
        vec![
            Effect::EnqueueStep {
                surface: 20,
                token: 200,
                step: AppDragStep::Drop { drag_id: d1, at: (8.0, 9.0) },
            },
            Effect::DestroyOffer(70),
            Effect::DestroySource(d1),
            Effect::Flush,
        ]
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn source_cancelled_distinguishes_outside_from_aborted_while_hovering() {
    // 1. After leaving all Rune windows -> outside = true.
    let mut state = State::Idle;
    let d1 = alloc_drag_id();
    let _ = start_v3(&mut state, d1);
    let _ = step_vec(
        &mut state,
        Event::OfferEnter {
            seat: 1,
            offer: 80,
            version: 3,
            serial: 1,
            surface: 10,
            target: Some(100),
            x: 1.0,
            y: 2.0,
            selected_action: SelectedAction::Move,
        },
    );
    let _ = step_vec(&mut state, Event::OfferLeave { seat: 1 });
    assert_eq!(
        step_vec(&mut state, Event::SourceCancelled { drag_id: d1 }),
        vec![
            Effect::DestroySource(d1),
            Effect::EnqueueStep {
                surface: 10,
                token: 100,
                step: AppDragStep::End { drag_id: d1, outside: true },
            },
            Effect::Flush,
        ]
    );

    // 2. While still hovering a Rune window (e.g. compositor abort/Escape) -> outside = false.
    let d2 = alloc_drag_id();
    let _ = start_v3(&mut state, d2);
    let _ = step_vec(
        &mut state,
        Event::OfferEnter {
            seat: 1,
            offer: 81,
            version: 3,
            serial: 2,
            surface: 20,
            target: Some(200),
            x: 3.0,
            y: 4.0,
            selected_action: SelectedAction::Move,
        },
    );
    assert_eq!(
        step_vec(&mut state, Event::SourceCancelled { drag_id: d2 }),
        vec![
            Effect::EnqueueStep {
                surface: 20,
                token: 200,
                step: AppDragStep::Leave { drag_id: d2 },
            },
            Effect::DestroyOffer(81),
            Effect::DestroySource(d2),
            Effect::EnqueueStep {
                surface: 10,
                token: 100,
                step: AppDragStep::End { drag_id: d2, outside: false },
            },
            Effect::Flush,
        ]
    );

    // 3. Stale cancelled event is ignored.
    assert!(step_vec(&mut state, Event::SourceCancelled { drag_id: d1 }).is_empty());
}

#[test]
fn unregistered_surface_rejects_without_mid_drag_destroy_and_cancels_as_outside() {
    let mut state = State::Idle;
    let d1 = alloc_drag_id();
    let _ = start_v3(&mut state, d1);
    let enter = step_vec(
        &mut state,
        Event::OfferEnter {
            seat: 1,
            offer: 90,
            version: 3,
            serial: 5,
            surface: 999,
            target: None,
            x: 10.0,
            y: 10.0,
            selected_action: SelectedAction::None,
        },
    );
    assert_eq!(
        enter,
        vec![
            Effect::AcceptOffer { offer: 90, serial: 5, mime: None },
            Effect::SetActions {
                offer: 90,
                actions: DND_ACTION_NONE,
                preferred: DND_ACTION_NONE,
            },
            Effect::Flush,
        ]
    );
    assert!(step_vec(&mut state, Event::OfferMotion { seat: 1, x: 15.0, y: 15.0 }).is_empty());
    assert_eq!(
        step_vec(&mut state, Event::SourceCancelled { drag_id: d1 }),
        vec![
            Effect::DestroyOffer(90),
            Effect::DestroySource(d1),
            Effect::EnqueueStep {
                surface: 10,
                token: 100,
                step: AppDragStep::End { drag_id: d1, outside: true },
            },
            Effect::Flush,
        ]
    );
}

#[test]
fn unregister_remote_target_rejects_offer_without_destroying_source() {
    let mut state = State::Idle;
    let d1 = alloc_drag_id();
    let _ = start_v3(&mut state, d1);
    let _ = step_vec(
        &mut state,
        Event::OfferEnter {
            seat: 1,
            offer: 91,
            version: 3,
            serial: 6,
            surface: 20,
            target: Some(200),
            x: 1.0,
            y: 1.0,
            selected_action: SelectedAction::Move,
        },
    );
    let effects = step_vec(&mut state, Event::UnregisterWindow { surface: 20, token: 200 });
    assert_eq!(
        effects,
        vec![
            Effect::AcceptOffer { offer: 91, serial: 6, mime: None },
            Effect::SetActions {
                offer: 91,
                actions: DND_ACTION_NONE,
                preferred: DND_ACTION_NONE,
            },
            Effect::Flush,
        ]
    );
    assert!(state.is_active(), "closing target window must keep drag alive");

    // Closing origin window destroys both offer and source.
    let close_origin = step_vec(&mut state, Event::UnregisterWindow { surface: 10, token: 100 });
    assert_eq!(
        close_origin,
        vec![Effect::DestroyOffer(91), Effect::DestroySource(d1), Effect::Flush]
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn cancel_local_seat_removed_external_finish_and_display_lost() {
    let mut state = State::Idle;
    let d1 = alloc_drag_id();
    let _ = start_v3(&mut state, d1);
    let _ = step_vec(
        &mut state,
        Event::OfferEnter {
            seat: 1,
            offer: 101,
            version: 3,
            serial: 1,
            surface: 20,
            target: Some(200),
            x: 1.0,
            y: 1.0,
            selected_action: SelectedAction::Move,
        },
    );
    // CancelLocal with active_id == Some(d1) is a no-op.
    assert!(step_vec(&mut state, Event::CancelLocal { active_id: Some(d1) }).is_empty());
    // CancelLocal with None tears down without End.
    assert_eq!(
        step_vec(&mut state, Event::CancelLocal { active_id: None }),
        vec![
            Effect::EnqueueStep {
                surface: 20,
                token: 200,
                step: AppDragStep::Leave { drag_id: d1 },
            },
            Effect::DestroyOffer(101),
            Effect::DestroySource(d1),
            Effect::Flush,
        ]
    );

    // SourceFinished while Active (external wildcard client) ends as outside = true.
    let d2 = alloc_drag_id();
    let _ = start_v3(&mut state, d2);
    assert_eq!(
        step_vec(&mut state, Event::SourceFinished { drag_id: d2 }),
        vec![
            Effect::DestroySource(d2),
            Effect::EnqueueStep {
                surface: 10,
                token: 100,
                step: AppDragStep::End { drag_id: d2, outside: true },
            },
            Effect::Flush,
        ]
    );

    // SeatRemoved on source seat ends as outside = false.
    let d3 = alloc_drag_id();
    let _ = start_v3(&mut state, d3);
    assert_eq!(
        step_vec(&mut state, Event::SeatRemoved { seat: 1 }),
        vec![
            Effect::DestroySource(d3),
            Effect::EnqueueStep {
                surface: 10,
                token: 100,
                step: AppDragStep::End { drag_id: d3, outside: false },
            },
            Effect::Flush,
        ]
    );

    // DisplayLost emits only End (caller abandons proxies without libwayland calls).
    let d4 = alloc_drag_id();
    let _ = start_v3(&mut state, d4);
    assert_eq!(
        step_vec(&mut state, Event::DisplayLost),
        vec![Effect::EnqueueStep {
            surface: 10,
            token: 100,
            step: AppDragStep::End { drag_id: d4, outside: false },
        }]
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn step_map_coalesces_hover_respects_tokens_and_reports_unconsumed_drops() {
    let mut map = AppDragStepMap::default();
    let d1 = alloc_drag_id();
    let d2 = alloc_drag_id();
    map.register(10, 1);
    assert!(!map.push(10, 99, AppDragStep::Hover { drag_id: d1, at: (0.0, 0.0) }));
    assert!(map.push(10, 1, AppDragStep::Hover { drag_id: d1, at: (1.0, 2.0) }));
    assert!(map.push(10, 1, AppDragStep::Hover { drag_id: d1, at: (3.0, 4.0) }));
    assert!(map.push(10, 1, AppDragStep::Hover { drag_id: d2, at: (5.0, 6.0) }));
    assert!(map.push(10, 1, AppDragStep::Leave { drag_id: d2 }));
    assert_eq!(
        map.take(10),
        vec![
            AppDragStep::Hover { drag_id: d1, at: (3.0, 4.0) },
            AppDragStep::Hover { drag_id: d2, at: (5.0, 6.0) },
            AppDragStep::Leave { drag_id: d2 },
        ]
    );

    // Stale token unregister is ignored; matching token returns unconsumed Drop drag IDs.
    assert!(map.push(10, 1, AppDragStep::Drop { drag_id: d1, at: (9.0, 9.0) }));
    assert!(map.unregister(10, 2).is_empty());
    assert_eq!(map.unregister(10, 1), vec![d1]);
    assert!(map.take(10).is_empty());
}

#[test]
fn state_tracks_active_origin_and_hovering_surface_across_lifecycle() {
    let mut state = State::Idle;
    let d1 = alloc_drag_id();
    assert!(!state.owns_active_origin(10));
    assert!(!state.is_hovering_surface(10));

    let _ = start_v3(&mut state, d1);
    assert!(state.owns_active_origin(10));
    assert!(!state.owns_active_origin(20));
    assert!(!state.is_hovering_surface(10));

    // Entering origin surface marks it hovering; unregistered target does not.
    let _ = step_vec(&mut state, Event::OfferEnter {
        seat: 1,
        offer: 50,
        version: 3,
        serial: 1,
        surface: 10,
        target: Some(100),
        x: 12.0,
        y: 14.0,
        selected_action: SelectedAction::Move,
    });
    assert!(state.owns_active_origin(10));
    assert!(state.is_hovering_surface(10));
    assert!(!state.is_hovering_surface(20));

    // Moving to a second Rune window keeps origin on surface 10 and moves hover to surface 20.
    let _ = step_vec(&mut state, Event::OfferLeave { seat: 1 });
    assert!(!state.is_hovering_surface(10));
    let _ = step_vec(&mut state, Event::OfferEnter {
        seat: 1,
        offer: 51,
        version: 3,
        serial: 2,
        surface: 20,
        target: Some(200),
        x: 30.0,
        y: 40.0,
        selected_action: SelectedAction::Move,
    });
    assert!(state.owns_active_origin(10));
    assert!(!state.owns_active_origin(20));
    assert!(!state.is_hovering_surface(10));
    assert!(state.is_hovering_surface(20));

    // Drop transitions to Dropped: neither origin ownership nor hover remains active.
    let _ = step_vec(&mut state, Event::OfferDrop { seat: 1 });
    assert!(!state.owns_active_origin(10));
    assert!(!state.is_hovering_surface(20));
    let _ = step_vec(&mut state, Event::SourceFinished { drag_id: d1 });
    assert_eq!(state, State::Idle);

    // Rejected unregistered offer (target = None) is not reported as hovering.
    let d2 = alloc_drag_id();
    let _ = start_v3(&mut state, d2);
    let _ = step_vec(&mut state, Event::OfferEnter {
        seat: 1,
        offer: 52,
        version: 3,
        serial: 3,
        surface: 10,
        target: None,
        x: 1.0,
        y: 1.0,
        selected_action: SelectedAction::None,
    });
    assert!(state.owns_active_origin(10));
    assert!(!state.is_hovering_surface(10));
    let _ = step_vec(&mut state, Event::SourceCancelled { drag_id: d2 });
    assert!(!state.owns_active_origin(10));
    assert!(!state.is_hovering_surface(10));
}

#[test]
fn dual_drag_resolves_source_actions_and_external_drop_outcomes() {
    use crate::DragOutcome;
    use crate::platform::wayland::drag_source::mime::DND_ACTION_ASK;

    assert_eq!(resolve_source_actions(None), APP_DRAG_ACTIONS);
    assert_eq!(resolve_source_actions(Some(DND_ACTION_COPY)), DND_ACTION_COPY);
    assert_eq!(resolve_source_actions(Some(DND_ACTION_MOVE)), DND_ACTION_MOVE);
    assert_eq!(
        resolve_source_actions(Some(DND_ACTION_COPY | DND_ACTION_ASK)),
        DND_ACTION_COPY | DND_ACTION_ASK
    );
    assert_eq!(resolve_source_actions(Some(DND_ACTION_ASK)), DND_ACTION_ASK | DND_ACTION_COPY);
    assert_eq!(resolve_source_actions(Some(DND_ACTION_NONE)), DND_ACTION_COPY);

    let start_dual = |state: &mut State, drag_id: AppDragId, ext: u32| -> Vec<Effect> {
        step_vec(
            state,
            Event::Start {
                drag_id,
                mime: private_mime(42, 0xfeed, drag_id),
                seat: 1,
                origin_surface: 10,
                origin_token: 100,
                serial: 7,
                manager_version: 3,
                external_actions: Some(ext),
            },
        )
    };

    // Copy-only dual drag never advertises Move to external apps and prefers Copy on Rune windows.
    let mut state = State::Idle;
    let d1 = alloc_drag_id();
    let started = start_dual(&mut state, d1, DND_ACTION_COPY);
    assert!(matches!(
        started.first(),
        Some(Effect::StartDrag { actions_mask: Some(DND_ACTION_COPY), .. })
    ));
    let enter = step_vec(
        &mut state,
        Event::OfferEnter {
            seat: 1,
            offer: 60,
            version: 3,
            serial: 8,
            surface: 20,
            target: Some(200),
            x: 5.0,
            y: 5.0,
            selected_action: SelectedAction::Copy,
        },
    );
    assert!(enter.contains(&Effect::SetActions {
        offer: 60,
        actions: APP_DRAG_ACTIONS,
        preferred: DND_ACTION_COPY,
    }));

    // Dropping on a Rune window transitions to Dropped, so SourceFinished emits no ExternalDrop.
    let _ = step_vec(&mut state, Event::OfferDrop { seat: 1 });
    assert_eq!(
        step_vec(&mut state, Event::SourceFinished { drag_id: d1 }),
        vec![Effect::DestroySource(d1), Effect::Flush]
    );

    // External drop while Active reports the compositor-selected action as ExternalDrop.
    let d2 = alloc_drag_id();
    let stale = alloc_drag_id();
    let _ = start_dual(&mut state, d2, DND_ACTION_COPY | DND_ACTION_MOVE);
    let _ = step_vec(&mut state, Event::SourceAction { drag_id: stale, mask: DND_ACTION_COPY });
    let _ = step_vec(&mut state, Event::SourceAction { drag_id: d2, mask: DND_ACTION_MOVE });
    let _ = step_vec(&mut state, Event::ExternalWriteFailed { drag_id: stale });
    assert_eq!(
        step_vec(&mut state, Event::SourceFinished { drag_id: d2 }),
        vec![
            Effect::DestroySource(d2),
            Effect::EnqueueStep {
                surface: 10,
                token: 100,
                step: AppDragStep::ExternalDrop { drag_id: d2, outcome: DragOutcome::Moved },
            },
            Effect::Flush,
        ]
    );

    // Missing SourceAction falls back conservatively (Copied for Copy|Move, MovedInferred for Move).
    let d3 = alloc_drag_id();
    let _ = start_dual(&mut state, d3, DND_ACTION_COPY | DND_ACTION_MOVE);
    assert!(step_vec(&mut state, Event::SourceFinished { drag_id: d3 }).contains(
        &Effect::EnqueueStep {
            surface: 10,
            token: 100,
            step: AppDragStep::ExternalDrop { drag_id: d3, outcome: DragOutcome::Copied },
        }
    ));
    let d4 = alloc_drag_id();
    let _ = start_dual(&mut state, d4, DND_ACTION_MOVE);
    assert!(step_vec(&mut state, Event::SourceFinished { drag_id: d4 }).contains(
        &Effect::EnqueueStep {
            surface: 10,
            token: 100,
            step: AppDragStep::ExternalDrop { drag_id: d4, outcome: DragOutcome::MovedInferred },
        }
    ));

    // A failed external pipe write downgrades the completed drop to Cancelled.
    let d5 = alloc_drag_id();
    let _ = start_dual(&mut state, d5, DND_ACTION_COPY | DND_ACTION_MOVE);
    let _ = step_vec(&mut state, Event::SourceAction { drag_id: d5, mask: DND_ACTION_MOVE });
    let _ = step_vec(&mut state, Event::ExternalWriteFailed { drag_id: d5 });
    assert!(step_vec(&mut state, Event::SourceFinished { drag_id: d5 }).contains(
        &Effect::EnqueueStep {
            surface: 10,
            token: 100,
            step: AppDragStep::ExternalDrop { drag_id: d5, outcome: DragOutcome::Cancelled },
        }
    ));
}