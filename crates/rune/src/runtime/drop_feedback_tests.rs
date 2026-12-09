//! Tests for file-drag operations (`DragOperations`), modifier keys (`Tx::drag_mods`),
//! per-target `El::drop_feedback`, `Tx::set_drop_operation` / `Tx::set_drop_description`,
//! and backward-compatible copy-only defaults.

use std::path::PathBuf;

use std::cell::RefCell;
use std::rc::Rc;

use crate::{
    App, AppSpec, Cx, DragOperation, DragOperations, DropDescription, DropDescriptionKind,
    DropFeedback, El, Env, FileDragId, Mods, Runtime, Tx, WindowSpec, col, el,
};

#[test]
fn drag_operations_resolve_follows_desktop_modifier_rules() {
    let all = DragOperations::ALL;
    assert_eq!(all.resolve(Mods::default()), Some(DragOperation::Copy));
    assert_eq!(all.resolve(Mods { shift: true, ..Mods::default() }), Some(DragOperation::Move));
    assert_eq!(all.resolve(Mods { ctrl: true, cmd: true, ..Mods::default() }), Some(DragOperation::Copy));
    assert_eq!(all.resolve(Mods { alt: true, ..Mods::default() }), Some(DragOperation::Link));
    assert_eq!(all.resolve(Mods { shift: true, ctrl: true, cmd: true, ..Mods::default() }), Some(DragOperation::Link));

    // Constrained to allowed operations: Shift when Move isn't allowed falls back to Copy.
    let copy_only = DragOperations::COPY;
    assert_eq!(copy_only.resolve(Mods { shift: true, ..Mods::default() }), Some(DragOperation::Copy));
    assert_eq!(DragOperations::MOVE.resolve(Mods::default()), Some(DragOperation::Move));
    assert_eq!(DragOperations::LINK.resolve(Mods::default()), Some(DragOperation::Link));
    assert_eq!(DragOperations::NONE.resolve(Mods { shift: true, ..Mods::default() }), None);
}

#[test]
fn drop_feedback_updates_on_stationary_modifier_change_and_reports_operation_on_drop() {
    #[derive(Default)]
    struct App {
        folder: String,
        dropped: Vec<(Option<DragOperation>, Mods, DragOperations, Vec<PathBuf>)>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        el().key("root").size(200.0, 200.0).child(
            el().key("folder")
                .size(120.0, 80.0)
                .on_drop_files(|s: &mut App, files, tx: &mut Tx| {
                    s.dropped.push((
                        tx.drop_operation(),
                        tx.drag_mods(),
                        tx.drag_operations(),
                        files.to_vec(),
                    ));
                })
                .drop_feedback(|s: &App, info| {
                    let Some(op) = info.default_operation() else {
                        return DropFeedback::none();
                    };
                    let desc = match op {
                        DragOperation::Move => DropDescription::move_to(&s.folder),
                        DragOperation::Link => DropDescription::link_in(&s.folder),
                        _ => DropDescription::copy_to(&s.folder),
                    };
                    DropFeedback::from(op).description(desc)
                }),
        )
    }

    let mut rt = Runtime::new(
        App { folder: "Documents".into(), ..App::default() },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Enter over folder with no modifiers -> Copy to Documents.
    rt.drag_files_with(vec!["a.txt".into()], Some((40.0, 40.0)), Mods::default(), DragOperations::ALL);
    rt.frame(0.016);
    assert_eq!(
        rt.drop_feedback(),
        Some(&DropFeedback::copy().description(DropDescription::copy_to("Documents"))),
    );

    // Hold Shift while stationary -> queues re-evaluation and switches to Move to Documents.
    let shift = Mods { shift: true, ..Mods::default() };
    assert!(rt.drag_files_to_with(Some((40.0, 40.0)), shift, DragOperations::ALL));
    rt.frame(0.016);
    assert_eq!(
        rt.drop_feedback(),
        Some(&DropFeedback::move_files().description(DropDescription::move_to("Documents"))),
    );

    // Move outside folder to empty root -> feedback resets to None (no drop target).
    assert!(rt.drag_files_to_with(Some((180.0, 180.0)), shift, DragOperations::ALL));
    rt.frame(0.016);
    assert_eq!(rt.drop_feedback(), Some(&DropFeedback::none()));

    // Move back onto folder and drop with Shift -> on_drop_files receives DragOperation::Move.
    assert!(rt.drag_files_to_with(Some((40.0, 40.0)), shift, DragOperations::ALL));
    rt.frame(0.016);
    rt.drop_files_with(vec!["a.txt".into()], Some((40.0, 40.0)), shift, DragOperations::ALL, None);
    rt.frame(0.016);
    assert_eq!(rt.drop_feedback(), None);
    assert_eq!(rt.state.dropped.len(), 1);
    assert_eq!(rt.state.dropped[0].0, Some(DragOperation::Move));
    assert!(rt.state.dropped[0].1.shift);
    assert_eq!(rt.state.dropped[0].2, DragOperations::ALL);
}

#[test]
fn drop_feedback_returning_none_refuses_headless_drop_and_constrains_to_allowed() {
    #[derive(Default)]
    struct App {
        allow_drop: bool,
        drops: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        el().key("zone")
            .size(100.0, 100.0)
            .on_drop_files(|s: &mut App, _, _| s.drops += 1)
            .drop_feedback(|s: &App, _| {
                if s.allow_drop {
                    DropFeedback::move_files()
                } else {
                    DropFeedback::none().description(DropDescription::none("Read-only folder"))
                }
            })
    }

    let mut rt = Runtime::new(App::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.drag_files_with(vec!["x.txt".into()], Some((20.0, 20.0)), Mods::default(), DragOperations::ALL);
    rt.frame(0.016);
    let fb = rt.drop_feedback().expect("feedback evaluated");
    assert_eq!(fb.operation(), None);
    assert_eq!(fb.drop_description().map(DropDescription::kind), Some(DropDescriptionKind::None));

    // Dropping while drop_feedback returns None must not invoke on_drop_files.
    rt.drop_files_with(vec!["x.txt".into()], Some((20.0, 20.0)), Mods::default(), DragOperations::ALL, None);
    rt.frame(0.016);
    assert_eq!(rt.state.drops, 0);

    // Even when allow_drop is true and target asks for Move, if source only allows Copy the
    // operation is constrained to None.
    rt.state.allow_drop = true;
    rt.drag_files_with(vec!["x.txt".into()], Some((20.0, 20.0)), Mods::default(), DragOperations::COPY);
    rt.frame(0.016);
    assert_eq!(rt.drop_feedback().and_then(DropFeedback::operation), None);
}

#[test]
fn tx_set_drop_operation_and_description_work_from_hover_and_move_and_clear_on_target_change() {
    #[derive(Default)]
    struct App {
        seen_drop_op: Option<DragOperation>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        col().size(200.0, 200.0).children([
            el().key("a")
                .size(200.0, 100.0)
                .on_drop_files(|s: &mut App, _, tx| s.seen_drop_op = tx.drop_operation())
                .on_drop_hover(|_: &mut App, over, tx| {
                    if over {
                        tx.set_drop_operation(Some(DragOperation::Move));
                        tx.set_drop_description(Some(DropDescription::move_to("Folder A")));
                    }
                }),
            el().key("b")
                .size(200.0, 100.0)
                .on_drop_files(|s: &mut App, _, tx| s.seen_drop_op = tx.drop_operation()),
        ])
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Hover A -> Move to Folder A.
    rt.drag_files_with(vec!["f.txt".into()], Some((50.0, 25.0)), Mods::default(), DragOperations::ALL);
    rt.frame(0.016);
    assert_eq!(
        rt.drop_feedback(),
        Some(&DropFeedback::move_files().description(DropDescription::move_to("Folder A"))),
    );

    // Move onto B -> A's override and description clear automatically; B uses Copy default.
    assert!(rt.drag_files_to_with(Some((50.0, 150.0)), Mods::default(), DragOperations::ALL));
    rt.frame(0.016);
    assert_eq!(rt.drop_feedback(), Some(&DropFeedback::copy()));

    // Move back to A and drop -> on_drop_files receives Move.
    assert!(rt.drag_files_to_with(Some((50.0, 25.0)), Mods::default(), DragOperations::ALL));
    rt.frame(0.016);
    rt.drop_files_with(vec!["f.txt".into()], Some((50.0, 25.0)), Mods::default(), DragOperations::ALL, None);
    rt.frame(0.016);
    assert_eq!(rt.state.seen_drop_op, Some(DragOperation::Move));
}

#[test]
fn plain_on_drop_files_stays_copy_only_even_with_shift_held() {
    #[derive(Default)]
    struct App {
        op: Option<DragOperation>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        el().key("plain")
            .size(100.0, 100.0)
            .on_drop_files(|s: &mut App, _, tx| s.op = tx.drop_operation())
    }

    let mut rt = Runtime::new(App::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let shift = Mods { shift: true, ..Mods::default() };
    rt.drag_files_with(vec!["f.txt".into()], Some((20.0, 20.0)), shift, DragOperations::ALL);
    rt.frame(0.016);
    // Unchanged default: plain on_drop_files never silently asks the OS to Move/delete sources.
    assert_eq!(rt.drop_feedback(), Some(&DropFeedback::copy()));

    rt.drop_files_with(vec!["f.txt".into()], Some((20.0, 20.0)), shift, DragOperations::ALL, None);
    rt.frame(0.016);
    assert_eq!(rt.state.op, Some(DragOperation::Copy));
}

#[test]
fn file_drag_id_is_monotonic_matches_drop_info_and_is_none_outside_drag() {
    assert_eq!(Tx::default().drag_id(), None);

    #[derive(Default)]
    struct Seen {
        events: Vec<(&'static str, Option<FileDragId>)>,
        feedback_ids: Rc<RefCell<Vec<FileDragId>>>,
    }

    fn view(s: &Seen, _: &mut Cx<Seen>) -> El {
        let fb_ids = s.feedback_ids.clone();
        col().key("root").size(200.0, 200.0)
            .on_drop_hover_within(|s: &mut Seen, over, tx| {
                s.events.push((if over { "within-on" } else { "within-off" }, tx.drag_id()));
            })
            .on_drop_move_within(|s: &mut Seen, _, tx| s.events.push(("within-move", tx.drag_id())))
            .child(
                el().key("zone-a")
                    .size(200.0, 100.0)
                    .on_press(|s: &mut Seen, tx: &mut Tx| s.events.push(("press", tx.drag_id())))
                    .on_drop_files(|s: &mut Seen, _, tx| s.events.push(("drop-a", tx.drag_id())))
                    .accepts_extensions(&["png"])
                    .drop_feedback(move |_: &Seen, info| {
                        fb_ids.borrow_mut().push(info.drag_id());
                        DropFeedback::from(info.default_operation())
                    })
                    .on_drop_hover(|s: &mut Seen, over, tx| {
                        s.events.push((if over { "hover-a-on" } else { "hover-a-off" }, tx.drag_id()));
                    })
                    .on_drop_move(|s: &mut Seen, _, tx| s.events.push(("move-a", tx.drag_id())))
                    .on_drop_rejected(|s: &mut Seen, _, tx| s.events.push(("reject-a", tx.drag_id()))),
            )
            .child(
                el().key("zone-b")
                    .size(200.0, 100.0)
                    .on_drop_files(|s: &mut Seen, _, tx| s.events.push(("drop-b", tx.drag_id())))
                    .on_drop_hover(|s: &mut Seen, over, tx| {
                        s.events.push((if over { "hover-b-on" } else { "hover-b-off" }, tx.drag_id()));
                    }),
            )
    }

    let spec = AppSpec::new("drag-id", (200.0, 200.0), Seen::default, view);
    let mut rt = App::new(spec)
        .on_file_drag(|s, active, tx| {
            s.events.push((if active { "win-enter" } else { "win-leave" }, tx.drag_id()));
        })
        .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Non-drop handler sees None.
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(0.016);
    assert_eq!(std::mem::take(&mut rt.state.events), [("press", None)]);

    // Drag 1: enter -> move across targets -> leave.
    let mixed = vec![PathBuf::from("a.png"), PathBuf::from("b.txt")];
    rt.drag_files_with(mixed.clone(), Some((40.0, 40.0)), Mods::default(), DragOperations::ALL);
    rt.frame(0.016);
    let ev1 = std::mem::take(&mut rt.state.events);
    let id1 = ev1[0].1.expect("win-enter has drag_id");
    assert!(id1.raw() >= 1);
    assert_eq!(
        ev1,
        [
            ("win-enter", Some(id1)),
            ("hover-a-on", Some(id1)),
            ("within-on", Some(id1)),
            ("move-a", Some(id1)),
            ("within-move", Some(id1)),
        ]
    );
    assert_eq!(*rt.state.feedback_ids.borrow(), [id1]);

    // Move within zone-a, then onto zone-b: id stays constant and win-enter does not repeat.
    assert!(rt.drag_files_to_with(Some((50.0, 50.0)), Mods::default(), DragOperations::ALL));
    rt.frame(0.016);
    assert_eq!(
        std::mem::take(&mut rt.state.events),
        [("move-a", Some(id1)), ("within-move", Some(id1))]
    );
    assert!(rt.drag_files_to_with(Some((50.0, 150.0)), Mods::default(), DragOperations::ALL));
    rt.frame(0.016);
    assert_eq!(
        std::mem::take(&mut rt.state.events),
        [
            ("hover-a-off", None),
            ("hover-b-on", Some(id1)),
            ("within-move", Some(id1)),
        ]
    );
    rt.drag_files_leave();
    rt.frame(0.016);
    assert_eq!(
        std::mem::take(&mut rt.state.events),
        [("hover-b-off", None), ("within-off", None), ("win-leave", None)]
    );

    // Drag 2: enter -> drop on zone-a (mixed accepted + rejected).
    rt.state.feedback_ids.borrow_mut().clear();
    rt.drag_files_with(mixed.clone(), Some((40.0, 40.0)), Mods::default(), DragOperations::ALL);
    rt.frame(0.016);
    let ev2 = std::mem::take(&mut rt.state.events);
    let id2 = ev2[0].1.expect("drag 2 has drag_id");
    assert!(id2 > id1 && id2.raw() > id1.raw(), "drag ids must increase monotonically");
    assert_eq!(*rt.state.feedback_ids.borrow(), [id2]);

    rt.drop_files_with(mixed, Some((40.0, 40.0)), Mods::default(), DragOperations::ALL, None);
    rt.frame(0.016);
    assert_eq!(
        std::mem::take(&mut rt.state.events),
        [
            ("hover-a-off", None),
            ("within-off", None),
            ("drop-a", Some(id2)),
            ("reject-a", Some(id2)),
            ("win-leave", None),
        ]
    );
    assert_eq!(*rt.state.feedback_ids.borrow(), [id2, id2]);

    // Drag 3: direct drop without prior enter still gets a fresh monotonic id and fires no unpaired win-leave.
    rt.state.feedback_ids.borrow_mut().clear();
    rt.drop_files_with(vec![PathBuf::from("c.png")], Some((40.0, 40.0)), Mods::default(), DragOperations::COPY, None);
    rt.frame(0.016);
    let ev3 = std::mem::take(&mut rt.state.events);
    assert_eq!(ev3.len(), 1);
    assert_eq!(ev3[0].0, "drop-a");
    let id3 = ev3[0].1.expect("direct drop gets drag_id");
    assert!(id3 > id2 && id3.raw() > id2.raw());
    assert_eq!(*rt.state.feedback_ids.borrow(), [id3]);
}

#[test]
fn on_file_drag_never_duplicates_works_without_targets_and_supports_window_spec_closures() {
    type DragTransition = (bool, Option<FileDragId>, Option<usize>, Mods, DragOperations);

    #[derive(Default)]
    struct State {
        transitions: Vec<DragTransition>,
    }

    let captured = Rc::new(RefCell::new(Vec::<bool>::new()));
    let captured_cb = captured.clone();
    let spec = AppSpec::new("win-drag", (200.0, 200.0), State::default, |_: &State, _: &mut Cx<State>| {
        el().key("empty").size(200.0, 200.0)
    });
    let window = WindowSpec::new("secondary", spec).on_file_drag(move |s, active, tx| {
        captured_cb.borrow_mut().push(active);
        s.transitions.push((
            active,
            tx.drag_id(),
            tx.drag_paths().map(|p| p.len()),
            tx.drag_mods(),
            tx.drag_operations(),
        ));
    });
    let mut rt = window.app.headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Window hook alone counts as a drop target for Wayland lazy binding.
    assert!(rt.core().has_drop_targets());

    // Extra leave before any drag fires nothing.
    rt.drag_files_leave();
    rt.frame(0.016);
    assert!(rt.state.transitions.is_empty());

    // Enter, duplicate enter while active, move, then leave + duplicate leave.
    let shift = Mods { shift: true, ..Mods::default() };
    rt.drag_files_with(vec![PathBuf::from("a.txt"), PathBuf::from("b.txt")], Some((10.0, 10.0)), shift, DragOperations::ALL);
    rt.frame(0.016);
    rt.drag_files_with(vec![PathBuf::from("a.txt"), PathBuf::from("b.txt")], Some((20.0, 20.0)), shift, DragOperations::ALL);
    rt.frame(0.016);
    let _ = rt.drag_files_to_with(Some((30.0, 30.0)), shift, DragOperations::ALL);
    rt.frame(0.016);
    assert_eq!(rt.state.transitions.len(), 1, "no duplicate true");
    let first_id = rt.state.transitions[0].1.expect("enter drag_id");
    assert_eq!(rt.state.transitions[0], (true, Some(first_id), Some(2), shift, DragOperations::ALL));

    rt.drag_files_leave();
    rt.drag_files_leave();
    rt.frame(0.016);
    rt.drag_files_leave();
    rt.frame(0.016);
    assert_eq!(rt.state.transitions.len(), 2, "no duplicate false");
    assert_eq!(rt.state.transitions[1], (false, None, None, Mods::default(), DragOperations::NONE));

    // Dropping on empty space with no drop targets still balances on_file_drag(true) with false.
    rt.drag_files(vec![PathBuf::from("c.txt")], Some((50.0, 50.0)));
    rt.frame(0.016);
    rt.drop_files(vec![PathBuf::from("c.txt")], Some((50.0, 50.0)));
    rt.frame(0.016);
    assert_eq!(rt.state.transitions.len(), 4);
    let second_id = rt.state.transitions[2].1.expect("second drag_id");
    assert!(second_id > first_id);
    assert!(rt.state.transitions[2].0 && !rt.state.transitions[3].0);
    assert_eq!(*captured.borrow(), [true, false, true, false]);
}

#[test]
fn drop_feedback_ask_accepts_constrains_for_dolphin_and_wayland_compositor_selected_action() {
    #[derive(Default)]
    struct Seen {
        hover_ops: Vec<(Option<DragOperation>, DragOperations, Mods)>,
        drop_seen: Vec<(Option<FileDragId>, Option<DragOperation>, DragOperations, Mods)>,
    }

    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().key("folder")
            .size(120.0, 80.0)
            .on_drop_files(|s: &mut Seen, _, tx| {
                s.drop_seen.push((tx.drag_id(), tx.drop_operation(), tx.drag_operations(), tx.drag_mods()));
            })
            .on_drop_move(|s: &mut Seen, _, tx| {
                s.hover_ops.push((tx.drop_operation(), tx.drag_operations(), tx.drag_mods()));
            })
            .drop_feedback(|_: &Seen, _| {
                DropFeedback::ask().accepts(DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK)
            })
    }

    let mut rt = Runtime::new(Seen::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Dolphin source (offers Copy | Move, no Ask): DropFeedback constrains accepted to Copy | Move
    // and clears preferred Ask to None, while drop is NOT refused.
    let dolphin = DragOperations::COPY | DragOperations::MOVE;
    rt.core_mut().drag_files_with_selected(
        vec![PathBuf::from("/tmp/f.txt")],
        Some((40.0, 40.0)),
        Mods::default(),
        dolphin,
        Some(DragOperation::Copy),
    );
    rt.frame(0.016);
    let fb = rt.drop_feedback().expect("feedback");
    assert_eq!(fb.accepted_operations(), dolphin);
    assert_eq!(fb.operation(), None);
    assert_eq!(rt.state.hover_ops.last(), Some(&(Some(DragOperation::Copy), dolphin, Mods::default())));

    // Compositor switches selected action to Move (Shift held) + live modifiers update.
    let shift = Mods { shift: true, ..Mods::default() };
    assert!(rt.core_mut().drag_files_to_with_selected(
        Some((40.0, 40.0)),
        Mods::default(),
        dolphin,
        Some(DragOperation::Move),
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.hover_ops.last(), Some(&(Some(DragOperation::Move), dolphin, Mods::default())));
    assert!(rt.core_mut().update_drag_mods(shift));
    rt.frame(0.016);
    assert_eq!(rt.state.hover_ops.last(), Some(&(Some(DragOperation::Move), dolphin, shift)));

    // Drop commits Move and reports source operations + mods.
    rt.drop_files_with(vec![PathBuf::from("/tmp/f.txt")], Some((40.0, 40.0)), shift, dolphin, Some(DragOperation::Move));
    rt.frame(0.016);
    assert_eq!(rt.state.drop_seen.len(), 1);
    assert_eq!(rt.state.drop_seen[0].1, Some(DragOperation::Move));
    assert_eq!(rt.state.drop_seen[0].2, dolphin);
    assert_eq!(rt.state.drop_seen[0].3, shift);
    assert!(!rt.core().has_pending_drop_finish());
}

#[test]
fn tx_finish_drop_resolves_ask_drop_ignores_stale_and_auto_cancels_unclaimed_or_superseded() {
    #[derive(Default)]
    struct App {
        pending_menu: Option<FileDragId>,
        sync_finish: Option<Option<DragOperation>>,
        drops: Vec<(FileDragId, Option<DragOperation>)>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        el().key("root").size(200.0, 200.0).child(
            el().key("folder")
                .size(100.0, 100.0)
                .on_drop_files(|s: &mut App, _, tx| {
                    let id = tx.drag_id().expect("drag id");
                    let op = tx.drop_operation();
                    s.drops.push((id, op));
                    if op == Some(DragOperation::Ask) {
                        if let Some(choice) = s.sync_finish {
                            tx.finish_drop(id, choice);
                        } else {
                            s.pending_menu = Some(id);
                        }
                    }
                })
                .drop_feedback(|_: &App, _| {
                    DropFeedback::ask().accepts(DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK)
                }),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let all = DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK;

    // 1. Deferred in-window Ask menu: offer stays pending until a later Tx::finish_drop call.
    rt.core_mut().drag_files_with_selected(
        vec![PathBuf::from("/tmp/a.txt")],
        Some((40.0, 40.0)),
        Mods::default(),
        all,
        Some(DragOperation::Ask),
    );
    rt.frame(0.016);
    assert_eq!(rt.drop_feedback().and_then(DropFeedback::operation), Some(DragOperation::Ask));
    assert_eq!(rt.drop_feedback().map(DropFeedback::accepted_operations), Some(all));

    rt.drop_files_with(vec![PathBuf::from("/tmp/a.txt")], Some((40.0, 40.0)), Mods::default(), all, Some(DragOperation::Ask));
    rt.frame(0.016);
    let ask_id = rt.state.pending_menu.take().expect("menu opened for Ask drop");
    assert!(rt.core().has_pending_drop_finish(), "Ask drop must remain pending across frames");
    assert!(rt.core_mut().take_drop_finishes().is_empty());

    // User clicks "Move here" on a later turn.
    rt.update(|_, tx| tx.finish_drop(ask_id, Some(DragOperation::Move)));
    rt.frame(0.016);
    assert_eq!(rt.core_mut().take_drop_finishes(), vec![(ask_id, Some(DragOperation::Move))]);
    assert!(!rt.core().has_pending_drop_finish());

    // Duplicate / stale finish_drop is a no-op.
    rt.update(|_, tx| tx.finish_drop(ask_id, Some(DragOperation::Copy)));
    rt.frame(0.016);
    assert!(rt.core_mut().take_drop_finishes().is_empty());

    // 2. Synchronous Tx::finish_drop inside on_drop_files latches immediately.
    rt.state.sync_finish = Some(Some(DragOperation::Copy));
    rt.drop_files_with(vec![PathBuf::from("/tmp/b.txt")], Some((40.0, 40.0)), Mods::default(), all, Some(DragOperation::Ask));
    rt.frame(0.016);
    let sync_id = rt.state.drops.last().unwrap().0;
    assert_eq!(rt.core_mut().take_drop_finishes(), vec![(sync_id, Some(DragOperation::Copy))]);
    assert!(!rt.core().has_pending_drop_finish());
    rt.state.sync_finish = None;

    // 3. Unclaimed Ask drop (empty space outside folder) auto-cancels immediately.
    rt.drop_files_with(vec![PathBuf::from("/tmp/c.txt")], Some((180.0, 180.0)), Mods::default(), all, Some(DragOperation::Ask));
    rt.frame(0.016);
    let finishes = rt.core_mut().take_drop_finishes();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].1, None);
    assert!(!rt.core().has_pending_drop_finish());

    // 4. Next drag entering while an Ask menu is still open auto-cancels the old Ask id.
    rt.drop_files_with(vec![PathBuf::from("/tmp/d.txt")], Some((40.0, 40.0)), Mods::default(), all, Some(DragOperation::Ask));
    rt.frame(0.016);
    let old_id = rt.state.pending_menu.take().expect("second menu");
    assert!(rt.core().has_pending_drop_finish());
    rt.drag_files_with(vec![PathBuf::from("/tmp/e.txt")], Some((40.0, 40.0)), Mods::default(), all);
    rt.frame(0.016);
    assert_eq!(rt.core_mut().take_drop_finishes(), vec![(old_id, None)]);
    // Late finish_drop for old_id must be ignored.
    rt.update(|_, tx| tx.finish_drop(old_id, Some(DragOperation::Move)));
    rt.frame(0.016);
    assert!(rt.core_mut().take_drop_finishes().is_empty());
}