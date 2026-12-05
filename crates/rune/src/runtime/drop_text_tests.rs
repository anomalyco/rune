//! Tests for `El::on_drop_text`: hover, move, nested targets, passive within-observers,
//! dual file+text precedence, file-filter isolation, `App::on_file_drag` isolation,
//! `DropFeedback` / `Tx::set_drop_operation` / `Ask` `Tx::finish_drop`, `has_drop_targets`,
//! and `FileDrop::dispatch_steps`.

use std::path::PathBuf;

use crate::drag_out::{DragOperation, DragOperations};
use crate::el::{DropFeedback, FileDragId};
use crate::window::{FileDrop, FileStep};
use crate::{App, AppSpec, Cx, El, Env, Mods, Runtime, Tx, el};

#[derive(Default)]
struct MixedApp {
    over: bool,
    within_over: bool,
    rejected_over: bool,
    window_file_drags: Vec<bool>,
    files: Vec<PathBuf>,
    texts: Vec<String>,
    moves: Vec<(f32, f32)>,
    within_moves: Vec<(f32, f32)>,
    last_point: Option<(f32, f32)>,
    last_paths_present: Option<bool>,
    last_op: Option<DragOperation>,
    last_drag_id: Option<FileDragId>,
    with_text_handler: bool,
    with_file_handler: bool,
    only_png: bool,
    claim_rejects: bool,
    refuse_feedback: bool,
    ask_mode: bool,
    override_op: Option<Option<DragOperation>>,
}

fn mixed_view(s: &MixedApp, _: &mut Cx<MixedApp>) -> El {
    let mut target = el()
        .key("target")
        .size(120.0, 40.0)
        .on_drop_hover(|s: &mut MixedApp, over, tx: &mut Tx| {
            s.over = over;
            if over {
                s.last_drag_id = tx.drag_id();
                s.last_paths_present = Some(tx.drag_paths().is_some());
                s.last_point = tx.drop_point().map(|p| (p.x, p.y));
                if let Some(op) = s.override_op {
                    tx.set_drop_operation(op);
                }
            }
        })
        .on_drop_move(|s: &mut MixedApp, p, _| s.moves.push((p.x, p.y)));
    if s.with_file_handler {
        target = target.on_drop_files(|s: &mut MixedApp, files, tx| {
            s.last_op = tx.drop_operation();
            s.last_point = tx.drop_point().map(|p| (p.x, p.y));
            s.files.extend_from_slice(files);
        });
    }
    if s.with_text_handler {
        target = target.on_drop_text(|s: &mut MixedApp, text, tx| {
            s.last_op = tx.drop_operation();
            s.last_point = tx.drop_point().map(|p| (p.x, p.y));
            s.last_paths_present = Some(tx.drag_paths().is_some());
            s.last_drag_id = tx.drag_id();
            s.texts.push(text.to_owned());
        });
    }
    if s.only_png {
        target = target.accepts_extensions(&["png"]);
    }
    if s.claim_rejects {
        target = target
            .on_drop_rejected(|_: &mut MixedApp, _, _| {})
            .on_drop_rejected_hover(|s: &mut MixedApp, over, _| s.rejected_over = over);
    }
    if s.refuse_feedback {
        target = target.drop_feedback(|_: &MixedApp, _| DropFeedback::none());
    } else if s.ask_mode {
        target = target.drop_feedback(|_: &MixedApp, _| {
            DropFeedback::ask().accepts(DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK)
        });
    }
    el().key("root")
        .size(200.0, 100.0)
        .on_drop_hover_within(|s: &mut MixedApp, over, _| s.within_over = over)
        .on_drop_move_within(|s: &mut MixedApp, p, _| s.within_moves.push((p.x, p.y)))
        .child(target)
}

#[test]
fn text_drop_hovers_moves_and_delivers_with_local_point() {
    let init = MixedApp { with_file_handler: true, with_text_handler: true, ..Default::default() };
    let mut rt = Runtime::new(init, mixed_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.drag_text(Some((30.0, 15.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.over, "on_drop_hover(true) must fire for text drag");
    assert!(rt.state.within_over, "ancestor on_drop_hover_within(true) observes accepted text drag");
    assert_eq!(rt.drop_hovered().as_deref(), Some("target"));
    assert_eq!(rt.state.last_paths_present, Some(false));
    assert_eq!(rt.state.last_point, Some((30.0, 15.0)));
    assert_eq!(rt.drop_feedback().and_then(|f| f.operation()), Some(DragOperation::Copy));
    let hover_id = rt.state.last_drag_id;
    assert!(hover_id.is_some());

    assert!(rt.drag_files_to(Some((45.0, 20.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.moves.last().copied(), Some((45.0, 20.0)));
    assert_eq!(rt.state.within_moves.last().copied(), Some((45.0, 20.0)));

    // Moving outside the 120x40 target clears hover and refuses feedback.
    assert!(rt.drag_files_to(Some((160.0, 80.0))));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.over);
    assert!(!rt.state.within_over);
    assert_eq!(rt.drop_feedback().and_then(|f| f.operation()), None);

    // Move back in and drop text.
    assert!(rt.drag_files_to(Some((50.0, 25.0))));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.over);

    rt.drop_text("selected browser text", Some((50.0, 25.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().take_last_drop_claimed());
    assert!(!rt.state.over);
    assert!(!rt.state.within_over);
    assert_eq!(rt.state.texts, vec!["selected browser text"]);
    assert!(rt.state.files.is_empty());
    assert_eq!(rt.state.last_point, Some((50.0, 25.0)));
    assert_eq!(rt.state.last_op, Some(DragOperation::Copy));
    assert_eq!(rt.state.last_drag_id, hover_id);
}

#[test]
fn dual_files_and_text_drag_prefers_files_when_target_takes_both_and_falls_back_to_text_otherwise() {
    // 1. Element with BOTH on_drop_files and on_drop_text: files win.
    let init = MixedApp { with_file_handler: true, with_text_handler: true, ..Default::default() };
    let mut rt = Runtime::new(init, mixed_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let path = PathBuf::from("/tmp/note.txt");
    rt.core_mut().drag_files_and_text_with_selected(
        vec![path.clone()],
        Some((20.0, 10.0)),
        Mods::default(),
        DragOperations::COPY,
        None,
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.state.over);
    assert_eq!(rt.state.last_paths_present, Some(true));

    rt.core_mut().drop_files_and_text_with(
        vec![path.clone()],
        "/tmp/note.txt",
        Some((20.0, 10.0)),
        Mods::default(),
        DragOperations::COPY,
        None,
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.files, vec![path.clone()]);
    assert!(rt.state.texts.is_empty(), "files must win on element that takes both");

    // 2. Element with ONLY on_drop_text: receives the text from a dual drag.
    let init = MixedApp { with_file_handler: false, with_text_handler: true, ..Default::default() };
    let mut rt = Runtime::new(init, mixed_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.core_mut().drag_files_and_text_with_selected(
        vec![path.clone()],
        Some((20.0, 10.0)),
        Mods::default(),
        DragOperations::COPY,
        None,
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.state.over);

    rt.core_mut().drop_files_and_text_with(
        vec![path],
        "fallback text",
        Some((20.0, 10.0)),
        Mods::default(),
        DragOperations::COPY,
        None,
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.state.files.is_empty());
    assert_eq!(rt.state.texts, vec!["fallback text"]);
}

#[test]
fn file_only_element_and_file_filters_do_not_hijack_or_block_text_drags() {
    let init = MixedApp {
        with_file_handler: true,
        with_text_handler: false,
        only_png: true,
        claim_rejects: true,
        ..Default::default()
    };
    let mut rt = Runtime::new(init, mixed_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.drag_text(Some((20.0, 10.0)));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.over);
    assert!(!rt.state.rejected_over, "pure text drag must not trigger file rejection hover");
    assert!(!rt.state.within_over, "pure text drag without any text target must not trigger within hover");
    assert_eq!(rt.drop_feedback().and_then(|f| f.operation()), None);

    rt.drop_text("ignored", Some((20.0, 10.0)));
    rt.frame(1.0 / 60.0);
    assert!(!rt.core_mut().take_last_drop_claimed());

    // Adding on_drop_text alongside accepts_extensions(&["png"]) accepts pure text drops.
    rt.update(|s, _| s.with_text_handler = true);
    rt.frame(1.0 / 60.0);

    rt.drag_text(Some((20.0, 10.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.over, "file extension filter must not block on_drop_text");
    assert!(!rt.state.rejected_over);

    rt.drop_text("hello", Some((20.0, 10.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().take_last_drop_claimed());
    assert_eq!(rt.state.texts, vec!["hello"]);
}

#[test]
fn innermost_text_target_wins_and_outer_file_target_wins_dual_drag() {
    #[derive(Default)]
    struct Nested {
        outer_files: Vec<PathBuf>,
        outer_texts: Vec<String>,
        inner_texts: Vec<String>,
        outer_over: bool,
        inner_over: bool,
    }

    fn view(_: &Nested, _: &mut Cx<Nested>) -> El {
        el().key("outer")
            .size(200.0, 200.0)
            .on_drop_files(|s: &mut Nested, f, _| s.outer_files.extend_from_slice(f))
            .on_drop_text(|s: &mut Nested, t, _| s.outer_texts.push(t.to_owned()))
            .on_drop_hover(|s: &mut Nested, over, _| s.outer_over = over)
            .child(
                el().key("inner")
                    .size(80.0, 80.0)
                    .on_drop_text(|s: &mut Nested, t, _| s.inner_texts.push(t.to_owned()))
                    .on_drop_hover(|s: &mut Nested, over, _| s.inner_over = over),
            )
    }

    let mut rt = Runtime::new(Nested::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Pure text over inner -> inner wins.
    rt.drag_text(Some((20.0, 20.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.inner_over && !rt.state.outer_over);
    rt.drop_text("inside", Some((20.0, 20.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.inner_texts, vec!["inside"]);
    assert!(rt.state.outer_texts.is_empty());

    // Pure text outside inner -> outer wins.
    rt.drop_text("outside", Some((150.0, 150.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer_texts, vec!["outside"]);

    // Dual file+text over inner -> outer's file target wins so existing file drops don't regress.
    let file = PathBuf::from("/tmp/photo.png");
    rt.core_mut().drop_files_and_text_with(
        vec![file.clone()],
        "/tmp/photo.png",
        Some((20.0, 20.0)),
        Mods::default(),
        DragOperations::COPY,
        None,
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer_files, vec![file]);
    assert_eq!(rt.state.inner_texts, vec!["inside"]);
}

#[test]
fn has_drop_targets_recognizes_on_drop_text_and_app_on_file_drag_skips_text() {
    let spec = AppSpec::new("text-drop", (200.0, 100.0), MixedApp::default, mixed_view);
    let app = App::new(spec).on_file_drag(|s, active, _| s.window_file_drags.push(active));
    let mut rt = app.headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().has_drop_targets(), "has_window_hook keeps has_drop_targets true");

    // Pure text drag must not trigger App::on_file_drag.
    rt.update(|s, _| s.with_text_handler = true);
    rt.frame(1.0 / 60.0);
    rt.drag_text(Some((20.0, 10.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.over);
    assert!(rt.state.window_file_drags.is_empty(), "App::on_file_drag must ignore pure text drags");
    rt.drop_text("hi", Some((20.0, 10.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.window_file_drags.is_empty());

    // Standalone tree with ONLY on_drop_text sets has_drop_targets = true (Wayland lazy binding).
    #[derive(Default)]
    struct Only(bool);
    let mut bare = Runtime::new(
        Only(false),
        |s: &Only, _: &mut Cx<Only>| {
            let root = el().size(100.0, 100.0);
            if s.0 { root.child(el().size(50.0, 50.0).on_drop_text(|_: &mut Only, _, _| {})) } else { root }
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    bare.frame(0.0);
    assert!(!bare.core().has_drop_targets());
    bare.update(|s, _| s.0 = true);
    bare.frame(1.0 / 60.0);
    assert!(bare.core().has_drop_targets());
}

#[test]
fn text_drop_supports_feedback_refusal_tx_override_ask_finish_and_dispatch_steps() {
    // 1. drop_feedback refusal prevents delivery and reports unclaimed.
    let init = MixedApp { with_text_handler: true, refuse_feedback: true, ..Default::default() };
    let mut rt = Runtime::new(init, mixed_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.drag_text(Some((20.0, 10.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.drop_feedback().and_then(|f| f.operation()), None);
    rt.drop_text("blocked", Some((20.0, 10.0)));
    rt.frame(1.0 / 60.0);
    assert!(!rt.core_mut().take_last_drop_claimed());
    assert!(rt.state.texts.is_empty());

    // 2. Wayland v3 Ask drop on text arms pending_ask_id until Tx::finish_drop resolves it.
    rt.update(|s, _| {
        s.refuse_feedback = false;
        s.ask_mode = true;
    });
    rt.frame(1.0 / 60.0);
    rt.drag_text_with(Some((20.0, 10.0)), Mods::default(), DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK);
    rt.frame(1.0 / 60.0);
    rt.drop_text_with("ask-me", Some((20.0, 10.0)), Mods::default(), DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK, Some(DragOperation::Ask));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.texts, vec!["ask-me"]);
    let ask_id = rt.state.last_drag_id.expect("drag id present");
    assert!(rt.core().has_pending_drop_finish());
    rt.update(|_, tx| tx.finish_drop(ask_id, Some(DragOperation::Move)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core_mut().take_drop_finishes(), vec![(ask_id, Some(DragOperation::Move))]);

    // 3. Tx::set_drop_operation(Some(Move)) override during hover applies on drop.
    rt.update(|s, _| {
        s.ask_mode = false;
        s.override_op = Some(Some(DragOperation::Move));
    });
    rt.frame(1.0 / 60.0);
    rt.drag_text_with(Some((20.0, 10.0)), Mods::default(), DragOperations::COPY | DragOperations::MOVE);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.drop_feedback().and_then(|f| f.operation()), Some(DragOperation::Move));
    rt.drop_text_with("moved", Some((20.0, 10.0)), Mods::default(), DragOperations::COPY | DragOperations::MOVE, None);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.last_op, Some(DragOperation::Move));

    // 4. FileDrop::dispatch_steps routes EnterTextWith and DropTextWith cleanly.
    rt.update(|s, _| {
        s.override_op = None;
        s.texts.clear();
    });
    rt.frame(1.0 / 60.0);
    let mut fd = FileDrop::default();
    assert!(fd.dispatch_steps(
        rt.core_mut(),
        vec![
            FileStep::EnterTextWith { at: (10.0, 10.0), mods: Mods::default(), allowed: DragOperations::COPY, operation: None },
            FileStep::DropTextWith { text: "via-step".into(), at: (10.0, 10.0), mods: Mods::default(), allowed: DragOperations::COPY, operation: Some(DragOperation::Copy) },
        ],
        |_| None,
        |_| None,
    ));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.texts, vec!["via-step"]);
}
