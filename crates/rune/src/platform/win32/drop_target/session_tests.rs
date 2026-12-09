use super::*;
use crate::Mods;

fn move_key(x: f32, y: f32) -> MoveKey {
    ((x, y), Mods::default(), DragOperations::COPY | DragOperations::MOVE)
}

fn enter(m: &mut SessionMachine<u32>, data: u32, files: bool, allowed: u32) -> (Attempt, Option<EndedSession<u32>>) {
    let (attempt, prior) = m.begin_enter();
    let chosen = resolve_effect_bits(files, allowed, None);
    let committed = m.commit_enter(EnterInput {
        attempt,
        data: Some(data),
        files,
        pt: (10, 20),
        allowed,
        chosen,
        pushed: files.then(|| move_key(10.0, 20.0)),
    });
    assert!(committed);
    (attempt, prior)
}

#[test]
fn normal_enter_feedback_over_drop_lifecycle_matches_dev_behaviour() {
    let mut m = SessionMachine::<u32>::default();
    assert!(matches!(m.state(), SessionState::Idle));

    // 1. DragEnter with files.
    let (attempt, prior) = enter(&mut m, 1, true, EFFECT_COPY | EFFECT_MOVE);
    assert!(prior.is_none());
    assert_eq!(m.finish_helper_enter(attempt, true), HelperEnterPost::Activated);

    // 2. Runtime sets Move feedback + description -> immediate COM plan.
    let fb = DropFeedback::move_files().description(DropDescription::move_to("Docs"));
    let plan = m.set_feedback(Some(fb.clone())).expect("feedback plan");
    assert_eq!(plan.attempt, attempt);
    assert_eq!(plan.new_effect, EFFECT_MOVE);
    assert!(plan.desc_changed);
    assert_eq!(
        m.finish_description(attempt, plan.desired.as_ref(), true),
        DescriptionPost::Applied,
    );
    assert_eq!(m.helper_over_target(attempt), Some(((10, 20), EFFECT_MOVE)));

    // 3. Repeating identical feedback emits no redundant COM plan.
    assert!(m.set_feedback(Some(fb)).is_none());

    // 4. DragOver with same move key coalesces; new position emits MoveWith.
    let over = m.begin_over((14, 24), EFFECT_COPY | EFFECT_MOVE).expect("over plan");
    assert_eq!(over.attempt, attempt);
    assert_eq!(over.chosen, EFFECT_MOVE);
    assert!(!over.desc_changed);
    assert!(!m.commit_over_move(attempt, move_key(10.0, 20.0)), "stationary move must coalesce");
    assert!(m.commit_over_move(attempt, move_key(14.0, 24.0)));

    // 5. Drop extracts ended session with feedback and wrote_description and resets to Idle.
    let ended = m.end_session().expect("ended session");
    assert!(ended.files);
    assert!(ended.helper_active);
    assert_eq!(ended.data, Some(1));
    assert!(ended.wrote_description);
    assert_eq!(ended.feedback.as_ref().and_then(|f| f.operation()), Some(DragOperation::Move));
    assert!(matches!(m.state(), SessionState::Idle));
    assert!(m.begin_over((14, 24), EFFECT_COPY).is_none());
    assert!(m.set_feedback(Some(DropFeedback::copy())).is_none());
}

#[test]
fn feedback_recorded_before_helper_activates_still_drives_drag_over_and_drop() {
    let mut m = SessionMachine::<u32>::default();
    let (attempt, _) = enter(&mut m, 7, true, EFFECT_COPY | EFFECT_MOVE);

    // Helper not active yet (e.g. CoCreateInstance failed or helper.DragEnter in flight).
    let fb = DropFeedback::move_files();
    assert!(m.set_feedback(Some(fb)).is_none());

    // Subsequent DragOver must still resolve Move using the stored feedback.
    let over = m.begin_over((20, 30), EFFECT_COPY | EFFECT_MOVE).expect("over plan");
    assert_eq!(over.attempt, attempt);
    assert_eq!(over.chosen, EFFECT_MOVE);
    assert!(!over.helper_active);

    let ended = m.end_session().expect("ended");
    assert_eq!(ended.feedback.as_ref().and_then(|f| f.operation()), Some(DragOperation::Move));
}

#[test]
fn reentrant_drag_leave_during_helper_drag_enter_fences_stale_continuation() {
    let mut m = SessionMachine::<u32>::default();
    let (a1, _) = enter(&mut m, 10, true, EFFECT_COPY);

    // While helper.DragEnter(a1) is in flight, STA pumps DragLeave.
    let ended = m.end_session().expect("reentrant leave ends session");
    assert!(ended.files);
    assert!(!ended.helper_active, "helper was not active yet when reentrant leave ran");
    assert!(matches!(m.state(), SessionState::Idle));

    // helper.DragEnter(a1) now returns Ok(()): must NOT mark Idle active and must ask caller
    // to balance the orphaned helper.DragEnter with helper.DragLeave.
    assert_eq!(m.finish_helper_enter(a1, true), HelperEnterPost::OrphanedLeaveHelper);
    assert!(matches!(m.state(), SessionState::Idle));
    assert_eq!(m.helper_over_target(a1), None);
    assert!(!m.commit_over_move(a1, move_key(99.0, 99.0)));
}

#[test]
fn reentrant_drag_enter_during_helper_drag_enter_fences_outer_attempt() {
    let mut m = SessionMachine::<u32>::default();
    let (a1, _) = enter(&mut m, 10, true, EFFECT_COPY);

    // While helper.DragEnter(a1) is in flight, STA pumps a brand-new DragEnter(a2).
    let (a2, prior) = enter(&mut m, 20, true, EFFECT_COPY);
    assert_ne!(a1, a2);
    assert_eq!(prior.as_ref().and_then(|p| p.data), Some(10));
    assert_eq!(m.finish_helper_enter(a2, true), HelperEnterPost::Activated);

    // Outer helper.DragEnter(a1) now returns: superseded, must leave a2 untouched and NOT call
    // helper.DragLeave (which would cancel a2's active helper).
    assert_eq!(m.finish_helper_enter(a1, true), HelperEnterPost::Superseded);
    match m.state() {
        SessionState::Active(s) => {
            assert_eq!(s.attempt, a2);
            assert_eq!(s.data, Some(20));
            assert!(s.helper_active);
        }
        SessionState::Idle => panic!("a2 must remain active"),
    }
}

#[test]
fn reentrant_leave_or_enter_during_pre_commit_com_aborts_stale_commit_enter() {
    let mut m = SessionMachine::<u32>::default();
    let (a1, prior) = m.begin_enter();
    assert!(prior.is_none());

    // Simulate STA pumping DragLeave while paths(data) or ensure_helper() is running.
    assert!(m.end_session().is_none());
    assert!(!m.commit_enter(EnterInput {
        attempt: a1,
        data: Some(1),
        files: true,
        pt: (1, 2),
        allowed: EFFECT_COPY,
        chosen: EFFECT_COPY,
        pushed: Some(move_key(1.0, 2.0)),
    }));
    assert!(matches!(m.state(), SessionState::Idle));

    // Simulate STA pumping DragEnter(a2) while a1's pre-commit COM call is running.
    let (a_outer, _) = m.begin_enter();
    let (a_inner, _) = enter(&mut m, 2, true, EFFECT_COPY);
    assert!(!m.commit_enter(EnterInput {
        attempt: a_outer,
        data: Some(1),
        files: true,
        pt: (3, 4),
        allowed: EFFECT_COPY,
        chosen: EFFECT_COPY,
        pushed: Some(move_key(3.0, 4.0)),
    }));
    match m.state() {
        SessionState::Active(s) => {
            assert_eq!(s.attempt, a_inner);
            assert_eq!(s.data, Some(2));
        }
        SessionState::Idle => panic!("inner DragEnter must stay active"),
    }
}

#[test]
fn reentrant_leave_or_new_enter_during_set_data_fences_description_and_helper_over() {
    let mut m = SessionMachine::<u32>::default();
    let (a1, _) = enter(&mut m, 1, true, EFFECT_COPY | EFFECT_MOVE);
    assert_eq!(m.finish_helper_enter(a1, true), HelperEnterPost::Activated);

    let fb = DropFeedback::move_files().description(DropDescription::move_to("Archive"));
    let plan = m.set_feedback(Some(fb)).expect("feedback plan");
    assert!(plan.desc_changed);

    // Case 1: DragLeave arrives while write_drop_description(a1) is running.
    let ended = m.end_session().expect("ended a1");
    assert!(!ended.wrote_description, "not yet recorded before SetData returned");
    assert_eq!(
        m.finish_description(a1, plan.desired.as_ref(), true),
        DescriptionPost::StaleUndo,
        "caller must clear orphaned description on stale IDataObject",
    );
    assert!(matches!(m.state(), SessionState::Idle));
    assert_eq!(m.helper_over_target(a1), None, "must not call helper.DragOver after DragLeave");

    // Case 2: Consecutive DragEnter(a2) arrives while write_drop_description(a1_bis) is running.
    let (a2, _) = enter(&mut m, 2, true, EFFECT_COPY | EFFECT_MOVE);
    assert_eq!(m.finish_helper_enter(a2, true), HelperEnterPost::Activated);
    let plan2 = m.set_feedback(Some(
        DropFeedback::copy().description(DropDescription::copy_to("Inbox")),
    )).expect("plan2");
    let (a3, prior) = enter(&mut m, 3, true, EFFECT_COPY);
    assert_eq!(prior.as_ref().and_then(|p| p.data), Some(2));
    assert_eq!(m.finish_helper_enter(a3, true), HelperEnterPost::Activated);

    // Late finish_description from a2 must NOT pollute a3's description flags.
    assert_eq!(
        m.finish_description(a2, plan2.desired.as_ref(), true),
        DescriptionPost::StaleUndo,
    );
    match m.state() {
        SessionState::Active(s) => {
            assert_eq!(s.attempt, a3);
            assert!(!s.wrote_description);
            assert!(s.applied_description.is_none());
        }
        SessionState::Idle => panic!("a3 must remain active"),
    }
    assert_eq!(m.helper_over_target(a2), None);
    assert!(!m.commit_over_move(a2, move_key(50.0, 60.0)));
}

#[test]
fn consecutive_drag_enter_without_leave_returns_prior_helper_and_description_for_cleanup() {
    let mut m = SessionMachine::<u32>::default();
    let (a1, prior1) = enter(&mut m, 100, true, EFFECT_COPY | EFFECT_MOVE);
    assert!(prior1.is_none());
    assert_eq!(m.finish_helper_enter(a1, true), HelperEnterPost::Activated);

    let fb = DropFeedback::move_files().description(DropDescription::move_to("Folder"));
    let plan = m.set_feedback(Some(fb)).expect("plan");
    assert_eq!(m.finish_description(a1, plan.desired.as_ref(), true), DescriptionPost::Applied);

    // Second DragEnter arrives directly without a preceding DragLeave.
    let (a2, prior2) = enter(&mut m, 200, false, EFFECT_COPY);
    assert_ne!(a1, a2);
    let prior2 = prior2.expect("consecutive DragEnter must surface prior active session for cleanup");
    assert!(prior2.files);
    assert!(prior2.helper_active);
    assert!(prior2.wrote_description);
    assert_eq!(prior2.data, Some(100));

    // New session starts completely fresh with no inherited feedback or description.
    match m.state() {
        SessionState::Active(s) => {
            assert_eq!(s.attempt, a2);
            assert_eq!(s.data, Some(200));
            assert!(!s.files);
            assert!(!s.helper_active);
            assert!(!s.wrote_description);
            assert!(s.applied_description.is_none());
            assert!(s.feedback.is_none());
        }
        SessionState::Idle => panic!("a2 must be active"),
    }
}

#[test]
fn reentrant_leave_during_helper_drag_over_blocks_stale_move_with() {
    let mut m = SessionMachine::<u32>::default();
    let (a1, _) = enter(&mut m, 1, true, EFFECT_COPY);
    assert_eq!(m.finish_helper_enter(a1, true), HelperEnterPost::Activated);

    let over = m.begin_over((30, 40), EFFECT_COPY).expect("over");
    assert_eq!(over.attempt, a1);

    // STA pumps DragLeave while helper.DragOver is in flight.
    let _ = m.end_session();
    assert!(!m.commit_over_move(over.attempt, move_key(30.0, 40.0)));
    assert!(matches!(m.state(), SessionState::Idle));
}

#[test]
fn exhaustive_interleaving_walk_preserves_fencing_and_cleanup_invariants() {
    #[derive(Clone, Copy)]
    enum Step {
        EnterFiles,
        EnterNoFiles,
        FinishHelperOk,
        FeedbackDesc,
        FinishDescOk,
        OverMove,
        Leave,
    }
    const ALPHABET: [Step; 7] = [
        Step::EnterFiles,
        Step::EnterNoFiles,
        Step::FinishHelperOk,
        Step::FeedbackDesc,
        Step::FinishDescOk,
        Step::OverMove,
        Step::Leave,
    ];

    // Drive every sequence up to length 5 while keeping a stale attempt captured from an earlier
    // phase to verify stale continuations never mutate Idle or a newer session.
    fn walk(depth: usize, m: &SessionMachine<u32>, stale: Option<Attempt>, next_data: u32) {
        if depth == 0 {
            return;
        }
        let desc = DropDescription::copy_to("Target");
        for step in ALPHABET {
            let mut m = m.clone();
            let mut stale = stale;
            let mut next_data = next_data;
            let prev_active = match m.state() {
                SessionState::Active(s) => Some((s.attempt, s.files, s.helper_active, s.wrote_description)),
                SessionState::Idle => None,
            };
            match step {
                Step::EnterFiles | Step::EnterNoFiles => {
                    let files = matches!(step, Step::EnterFiles);
                    let (attempt, prior) = m.begin_enter();
                    assert_eq!(prior.is_some(), prev_active.is_some());
                    if let (Some(p), Some((_, pf, ph, pw))) = (prior, prev_active) {
                        assert_eq!((p.files, p.helper_active, p.wrote_description), (pf, ph, pw));
                    }
                    if let Some((pa, ..)) = prev_active {
                        stale = Some(pa);
                    }
                    let committed = m.commit_enter(EnterInput {
                        attempt,
                        data: Some(next_data),
                        files,
                        pt: (1, 1),
                        allowed: EFFECT_COPY,
                        chosen: resolve_effect_bits(files, EFFECT_COPY, None),
                        pushed: files.then(|| move_key(1.0, 1.0)),
                    });
                    assert!(committed);
                    next_data += 1;
                }
                Step::FinishHelperOk => {
                    if let Some(s_att) = stale {
                        let before = m.clone();
                        let post = m.finish_helper_enter(s_att, true);
                        assert!(matches!(post, HelperEnterPost::OrphanedLeaveHelper | HelperEnterPost::Superseded));
                        assert_eq!(m, before, "stale finish_helper_enter must never mutate state");
                    }
                    if let Some((a, ..)) = prev_active {
                        assert_eq!(m.finish_helper_enter(a, true), HelperEnterPost::Activated);
                    }
                }
                Step::FeedbackDesc => {
                    let _ = m.set_feedback(Some(DropFeedback::copy().description(desc.clone())));
                }
                Step::FinishDescOk => {
                    if let Some(s_att) = stale {
                        let before = m.clone();
                        assert_eq!(m.finish_description(s_att, Some(&desc), true), DescriptionPost::StaleUndo);
                        assert_eq!(m, before, "stale finish_description must never mutate state");
                    }
                    if let Some((a, ..)) = prev_active {
                        assert_eq!(m.finish_description(a, Some(&desc), true), DescriptionPost::Applied);
                    }
                }
                Step::OverMove => {
                    if let Some(s_att) = stale {
                        let before = m.clone();
                        assert!(!m.commit_over_move(s_att, move_key(9.0, 9.0)));
                        assert_eq!(m, before, "stale commit_over_move must never mutate state");
                    }
                    if let Some(plan) = m.begin_over((5, 5), EFFECT_COPY) {
                        let _ = m.commit_over_move(plan.attempt, move_key(5.0, 5.0));
                    }
                }
                Step::Leave => {
                    let ended = m.end_session();
                    assert_eq!(ended.is_some(), prev_active.is_some());
                    if let Some((pa, ..)) = prev_active {
                        stale = Some(pa);
                    }
                    assert!(matches!(m.state(), SessionState::Idle));
                }
            }
            walk(depth - 1, &m, stale, next_data);
        }
    }

    walk(5, &SessionMachine::default(), None, 1);
}

#[test]
fn dev_reference_matches_non_reentrant_lifecycle_walk() {
    // Literal transcription of origin/dev's flat Dest fields and branches; never calls production
    // helpers so any unintended drift in non-reentrant behaviour fails immediately.
    #[derive(Clone, Default)]
    struct DevDest {
        helper_active: bool,
        data: Option<u32>,
        files: bool,
        last_pt: (i32, i32),
        last_allowed: u32,
        last_effect: u32,
        last_pushed: Option<MoveKey>,
        feedback: Option<DropFeedback>,
        wrote_description: bool,
        applied_description: Option<DropDescription>,
    }

    fn dev_resolve_effect(has_files: bool, allowed: u32, feedback: Option<&DropFeedback>) -> u32 {
        if !has_files {
            return 0;
        }
        match feedback {
            Some(fb) => {
                let want = match fb.operation() {
                    Some(DragOperation::Copy) => 1,
                    Some(DragOperation::Move) => 2,
                    Some(DragOperation::Link) => 4,
                    Some(DragOperation::Ask) | None => 0,
                    Some(_) => 0,
                };
                want & allowed
            }
            None => 1 & allowed,
        }
    }

    #[derive(Clone, Copy)]
    enum Op {
        EnterFiles,
        EnterNoFiles,
        FeedbackMoveDesc,
        FeedbackNone,
        OverMove,
        Leave,
    }
    const OPS: [Op; 6] = [
        Op::EnterFiles,
        Op::EnterNoFiles,
        Op::FeedbackMoveDesc,
        Op::FeedbackNone,
        Op::OverMove,
        Op::Leave,
    ];

    fn walk(depth: usize, dev: &DevDest, m: &SessionMachine<u32>, next_data: u32) {
        if depth == 0 {
            return;
        }
        let fb_move = DropFeedback::move_files().description(DropDescription::move_to("Docs"));
        for op in OPS {
            let mut dev = dev.clone();
            let mut m = m.clone();
            let mut next_data = next_data;
            match op {
                Op::EnterFiles | Op::EnterNoFiles => {
                    let has_files = matches!(op, Op::EnterFiles);
                    let allowed = EFFECT_COPY | EFFECT_MOVE;
                    let dev_chosen = dev_resolve_effect(has_files, allowed, None);
                    // differs from dev: consecutive DragEnter without DragLeave now extracts the
                    // prior active session for cleanup (clear description, helper.DragLeave, Leave)
                    // instead of silently overwriting flat Dest fields.
                    let had_active = matches!(m.state(), SessionState::Active(_));
                    let (attempt, prior) = m.begin_enter();
                    assert_eq!(prior.is_some(), had_active);
                    if let Some(p) = prior {
                        assert_eq!(
                            (p.files, p.helper_active, p.wrote_description, p.data),
                            (dev.files, dev.helper_active, dev.wrote_description, dev.data),
                        );
                    }
                    let chosen = resolve_effect_bits(has_files, allowed, None);
                    assert_eq!(chosen, dev_chosen);
                    let pushed = has_files.then(|| move_key(10.0, 20.0));
                    assert!(m.commit_enter(EnterInput {
                        attempt,
                        data: Some(next_data),
                        files: has_files,
                        pt: (10, 20),
                        allowed,
                        chosen,
                        pushed,
                    }));
                    assert_eq!(m.finish_helper_enter(attempt, true), HelperEnterPost::Activated);

                    dev.files = has_files;
                    dev.helper_active = true;
                    dev.data = Some(next_data);
                    dev.last_pt = (10, 20);
                    dev.last_allowed = allowed;
                    dev.last_effect = dev_chosen;
                    dev.feedback = None;
                    dev.wrote_description = false;
                    dev.applied_description = None;
                    dev.last_pushed = pushed;
                    next_data += 1;
                }
                Op::FeedbackMoveDesc | Op::FeedbackNone => {
                    let fb = match op {
                        Op::FeedbackMoveDesc => Some(fb_move.clone()),
                        Op::FeedbackNone => None,
                        _ => unreachable!(),
                    };
                    // Dev reference:
                    dev.feedback = fb.clone();
                    let dev_plan = if !dev.helper_active {
                        None
                    } else {
                        let new_effect = dev_resolve_effect(dev.files, dev.last_allowed, dev.feedback.as_ref());
                        let desired = if dev.files {
                            dev.feedback.as_ref().and_then(|f| f.drop_description()).cloned()
                        } else {
                            None
                        };
                        let desc_changed = desired != dev.applied_description
                            && (desired.is_some() || dev.wrote_description);
                        let effect_changed = new_effect != dev.last_effect;
                        if !desc_changed && !effect_changed {
                            None
                        } else {
                            dev.last_effect = new_effect;
                            if desc_changed {
                                match desired.as_ref() {
                                    Some(desc) => {
                                        dev.wrote_description = true;
                                        dev.applied_description = Some(desc.clone());
                                    }
                                    None => {
                                        dev.wrote_description = false;
                                        dev.applied_description = None;
                                    }
                                }
                            }
                            Some((dev.last_pt, new_effect, desired, desc_changed))
                        }
                    };
                    // Machine under test:
                    let got_plan = m.set_feedback(fb).map(|plan| {
                        if plan.desc_changed {
                            let post = m.finish_description(plan.attempt, plan.desired.as_ref(), true);
                            assert!(matches!(post, DescriptionPost::Applied | DescriptionPost::Cleared));
                        }
                        (plan.last_pt, plan.new_effect, plan.desired, plan.desc_changed)
                    });
                    assert_eq!(got_plan, dev_plan);
                }
                Op::OverMove => {
                    let pt = (14, 24);
                    let allowed = EFFECT_COPY | EFFECT_MOVE;
                    let key = move_key(14.0, 24.0);
                    // Dev reference:
                    let dev_chosen = dev_resolve_effect(dev.files, allowed, dev.feedback.as_ref());
                    dev.last_pt = pt;
                    dev.last_allowed = allowed;
                    dev.last_effect = dev_chosen;
                    let dev_desired = if dev.files {
                        dev.feedback.as_ref().and_then(|f| f.drop_description()).cloned()
                    } else {
                        None
                    };
                    let dev_desc_changed = dev_desired != dev.applied_description
                        && (dev_desired.is_some() || dev.wrote_description);
                    if dev_desc_changed {
                        match dev_desired.as_ref() {
                            Some(desc) => {
                                dev.wrote_description = true;
                                dev.applied_description = Some(desc.clone());
                            }
                            None => {
                                dev.wrote_description = false;
                                dev.applied_description = None;
                            }
                        }
                    }
                    let dev_helper_over = dev.helper_active.then_some((pt, dev_chosen));
                    let dev_pushed = if dev.files && dev.last_pushed != Some(key) {
                        dev.last_pushed = Some(key);
                        true
                    } else {
                        false
                    };
                    // Machine under test:
                    let (got_chosen, got_desc_changed, got_helper_over, got_pushed) =
                        match m.begin_over(pt, allowed) {
                            None => (0, false, None, false),
                            Some(plan) => {
                                if plan.desc_changed {
                                    let _ = m.finish_description(plan.attempt, plan.desired.as_ref(), true);
                                }
                                let helper_over = m.helper_over_target(plan.attempt);
                                let pushed = if plan.files {
                                    m.commit_over_move(plan.attempt, key)
                                } else {
                                    false
                                };
                                (plan.chosen, plan.desc_changed, helper_over, pushed)
                            }
                        };
                    assert_eq!(
                        (got_chosen, got_desc_changed, got_helper_over, got_pushed),
                        (dev_chosen, dev_desc_changed, dev_helper_over, dev_pushed),
                    );
                }
                Op::Leave => {
                    let dev_out = (
                        std::mem::replace(&mut dev.files, false),
                        std::mem::replace(&mut dev.helper_active, false),
                        dev.data.take(),
                        std::mem::replace(&mut dev.wrote_description, false),
                    );
                    dev.applied_description = None;
                    dev.feedback = None;
                    dev.last_pushed = None;
                    dev.last_allowed = 0;
                    dev.last_effect = 0;

                    let got_out = match m.end_session() {
                        Some(e) => (e.files, e.helper_active, e.data, e.wrote_description),
                        None => (false, false, None, false),
                    };
                    assert_eq!(got_out, dev_out);
                }
            }
            walk(depth - 1, &dev, &m, next_data);
        }
    }

    walk(5, &DevDest::default(), &SessionMachine::default(), 1);
}

#[cfg(not(target_os = "windows"))]
#[path = "../dib.rs"]
mod dib_portable;

#[cfg(not(target_os = "windows"))]
#[path = "../drop_target.rs"]
mod drop_target_portable;

#[cfg(not(target_os = "windows"))]
#[path = "../../../window/win32/slot.rs"]
mod slot_portable;

#[cfg(not(target_os = "windows"))]
#[path = "../../../window/win32/handover.rs"]
mod handover_portable;

#[cfg(not(all(target_os = "windows", feature = "windows-system-material")))]
#[path = "../../../system_material/windows/policy.rs"]
mod policy_portable;

#[cfg(not(target_os = "windows"))]
#[test]
fn ole_apartment_balances_once_per_registration_and_com_guard_catches_panics() {
    use drop_target_portable::{OleApartment, run_com_drop_guarded};

    // Uninitialized registration (e.g. OleInitialize failed or duplicate claim rejected) never
    // calls OleUninitialize.
    let mut uninit = OleApartment::default();
    assert!(!uninit.take_uninitialize());
    assert!(!uninit.take_uninitialize());

    // Initialized registration balances OleUninitialize once (whether on RegisterDragDrop error
    // or uninstall_hwnd) and never double-uninitializes.
    let mut init = OleApartment::initialized();
    assert!(init.take_uninitialize());
    assert!(!init.take_uninitialize());

    // Normal Ok / Err COM bodies pass through without fallback override.
    assert_eq!(run_com_drop_guarded::<&str>(|| Ok(())), (None, Ok(())));
    assert_eq!(run_com_drop_guarded(|| Err("e_fail")), (None, Err("e_fail")));

    // Panicking COM body returns EFFECT_NONE + Ok(()) without unwinding across extern "system".
    assert_eq!(
        run_com_drop_guarded::<&str>(|| panic!("com callback panic")),
        (Some(EFFECT_NONE), Ok(())),
    );
}
