//! Cross-target `El::on_drop_file_handles`, `El::on_drop_rejected_file_handles`,
//! desktop path delivery, and web opaque drag-over hover + `FileHandle` drop routing.
use std::path::{Path, PathBuf};

use crate::{
    Cx, DragOperation, DragOperations, DropFeedback, El, Env, FileHandle, Mods, Runtime, el,
};

type PaneDroppedItem = (String, Option<String>, Option<u64>, Vec<u8>, Option<PathBuf>);
type PickerDroppedItem = (String, Option<String>, Option<u64>, Vec<u8>);

#[derive(Default)]
struct PaneApp {
    pane_over: bool,
    picker_over: bool,
    picker_rejected_over: bool,
    within_over: bool,
    pane_dropped: Vec<PaneDroppedItem>,
    picker_dropped: Vec<PickerDroppedItem>,
    picker_rejected: Vec<String>,
    desktop_paths: Vec<PathBuf>,
    last_point: Option<(f32, f32)>,
    last_op: Option<DragOperation>,
    hover_drag_paths_seen: Vec<bool>,
    picker_claims_rejects: bool,
    read_only: bool,
}

fn pane_view(s: &PaneApp, _cx: &mut Cx<PaneApp>) -> El {
    let mut picker = el()
        .key("picker")
        .size(100.0, 100.0)
        .accepts_extensions(&["png", "jpg"])
        .on_drop_file_handles(|s: &mut PaneApp, files, tx| {
            s.last_point = tx.drop_point().map(|p| (p.x, p.y));
            s.last_op = tx.drop_operation();
            for f in files {
                let bytes = f.read_bytes().unwrap_or_default();
                s.picker_dropped.push((f.name().to_owned(), f.mime().map(str::to_owned), f.size(), bytes));
            }
        })
        .on_drop_hover(|s: &mut PaneApp, over, tx| {
            s.picker_over = over;
            if over {
                s.hover_drag_paths_seen.push(tx.drag_paths().is_some());
            }
        });
    if s.picker_claims_rejects {
        picker = picker
            .on_drop_rejected_file_handles(|s: &mut PaneApp, files, _| {
                s.picker_rejected.extend(files.iter().map(|f| f.name().to_owned()));
            })
            .on_drop_rejected_hover(|s: &mut PaneApp, over, _| s.picker_rejected_over = over);
    }

    el().key("pane")
        .w_full()
        .h_full()
        .on_drop_hover_within(|s: &mut PaneApp, over, _| s.within_over = over)
        .on_drop_file_handles(|s: &mut PaneApp, files, tx| {
            s.last_point = tx.drop_point().map(|p| (p.x, p.y));
            s.last_op = tx.drop_operation();
            for f in files {
                let bytes = f.read_bytes().unwrap_or_default();
                s.pane_dropped.push((
                    f.name().to_owned(),
                    f.mime().map(str::to_owned),
                    f.size(),
                    bytes,
                    f.path().map(Path::to_path_buf),
                ));
            }
        })
        .on_drop_files(|s: &mut PaneApp, files, _| {
            s.desktop_paths.extend_from_slice(files);
        })
        .on_drop_hover(|s: &mut PaneApp, over, _| s.pane_over = over)
        .drop_feedback(|s: &PaneApp, info| {
            if s.read_only {
                return DropFeedback::none();
            }
            DropFeedback::from(info.default_operation())
        })
        .child(picker)
}

#[test]
fn web_opaque_hover_and_handle_drop_route_through_hit_test_and_accepts_extensions() {
    let mut rt = Runtime::new(PaneApp::default(), pane_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Opaque web hover over the image picker optimistically accepts (browsers hide filenames during dragover).
    rt.drag_file_handles(Some((40.0, 50.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.picker_over, "picker must receive on_drop_hover(true) on web dragover");
    assert!(!rt.state.pane_over, "inner picker wins hover over enclosing pane");
    assert!(rt.state.within_over, "enclosing pane receives on_drop_hover_within(true)");
    assert_eq!(rt.state.hover_drag_paths_seen, vec![false], "opaque web drag exposes no local paths");
    assert_eq!(rt.drop_feedback().and_then(|f| f.operation()), Some(DragOperation::Copy));

    // 2. Dropping a matching PNG lands on the picker with readable bytes, mime, size, and drop_point.
    let png = FileHandle::from_bytes("photo.PNG", b"PNGDATA".to_vec()).with_mime("image/png");
    rt.drop_file_handles(vec![png], Some((40.0, 50.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().take_last_drop_claimed(), "matching drop must report claimed");
    assert!(!rt.state.picker_over && !rt.state.within_over, "drop clears hover state");
    assert_eq!(
        rt.state.picker_dropped,
        vec![("photo.PNG".into(), Some("image/png".into()), Some(7), b"PNGDATA".to_vec())]
    );
    assert_eq!(rt.state.last_point, Some((40.0, 50.0)));
    assert_eq!(rt.state.last_op, Some(DragOperation::Copy));
    assert!(rt.state.pane_dropped.is_empty());

    // 3. Dropping a non-image over the picker bubbles up to the enclosing pane when picker doesn't claim rejects.
    let pdf = FileHandle::from_bytes("spec.pdf", b"%PDF".to_vec()).with_mime("application/pdf");
    rt.drag_file_handles(Some((40.0, 50.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.picker_over);
    rt.drop_file_handles(vec![pdf], Some((40.0, 50.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().take_last_drop_claimed(), "enclosing pane claims bubbled drop");
    assert!(!rt.state.picker_over);
    assert_eq!(rt.state.pane_dropped.len(), 1);
    assert_eq!(rt.state.pane_dropped[0].0, "spec.pdf");
    assert_eq!(rt.state.pane_dropped[0].1.as_deref(), Some("application/pdf"));
    assert_eq!(rt.state.pane_dropped[0].2, Some(4));
    assert_eq!(rt.state.pane_dropped[0].3, b"%PDF");
    assert_eq!(rt.state.pane_dropped[0].4, None, "web/memory handle has no filesystem path");

    // 4. With on_drop_rejected_file_handles, a mixed drop splits accepted and rejected cleanly on the picker.
    rt.update(|s, _| {
        s.picker_claims_rejects = true;
        s.picker_dropped.clear();
        s.pane_dropped.clear();
    });
    rt.frame(1.0 / 60.0);
    let jpg = FileHandle::from_bytes("a.jpg", b"JPG".to_vec()).with_mime("image/jpeg");
    let doc = FileHandle::from_bytes("b.txt", b"TXT".to_vec()).with_mime("text/plain");
    rt.drop_file_handles(vec![jpg, doc], Some((40.0, 50.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().take_last_drop_claimed());
    assert_eq!(rt.state.picker_dropped.len(), 1);
    assert_eq!(rt.state.picker_dropped[0].0, "a.jpg");
    assert_eq!(rt.state.picker_rejected, vec!["b.txt".to_owned()]);
    assert!(rt.state.pane_dropped.is_empty());
}

#[test]
fn desktop_path_drops_deliver_to_both_on_drop_files_and_on_drop_file_handles() {
    let mut rt = Runtime::new(PaneApp::default(), pane_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Drop a .txt on the pane (outside the 100x100 picker) via desktop drop_files.
    let path = PathBuf::from("notes/meeting.txt");
    rt.drag_files(vec![path.clone()], Some((200.0, 120.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.pane_over);
    rt.drop_files(vec![path.clone()], Some((200.0, 120.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().take_last_drop_claimed());
    assert_eq!(rt.state.desktop_paths, vec![path.clone()], "existing on_drop_files stays unchanged");
    assert_eq!(rt.state.pane_dropped.len(), 1);
    assert_eq!(rt.state.pane_dropped[0].0, "meeting.txt");
    assert_eq!(rt.state.pane_dropped[0].4, Some(path));
}

#[test]
fn desktop_only_on_drop_files_is_skipped_for_web_handles_and_unclaimed_reports_false() {
    #[derive(Default)]
    struct SplitApp {
        desktop_hits: usize,
        handle_hits: Vec<String>,
        has_outer: bool,
    }
    let view = |s: &SplitApp, _cx: &mut Cx<SplitApp>| {
        let inner = el()
            .key("desktop-only")
            .size(100.0, 100.0)
            .on_drop_files(|s: &mut SplitApp, _, _| s.desktop_hits += 1);
        let root = el().key("root").w_full().h_full().child(inner);
        if s.has_outer {
            root.on_drop_file_handles(|s: &mut SplitApp, files, _| {
                s.handle_hits.extend(files.iter().map(|f| f.name().to_owned()));
            })
        } else {
            root
        }
    };

    let mut rt = Runtime::new(SplitApp::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. With no handle target anywhere, desktop-only on_drop_files does not claim web hover or drop.
    rt.drag_file_handles(Some((50.0, 50.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.drop_feedback().and_then(|f| f.operation()), None);
    rt.drop_file_handles(vec![FileHandle::from_bytes("a.txt", b"x".to_vec())], Some((50.0, 50.0)));
    rt.frame(1.0 / 60.0);
    assert!(!rt.core_mut().take_last_drop_claimed(), "unclaimed web drop lets browser fall back to focused text field");
    assert_eq!(rt.state.desktop_hits, 0);

    // 2. With an outer on_drop_file_handles target, desktop-only inner target is skipped and outer receives the drop.
    rt.update(|s, _| s.has_outer = true);
    rt.frame(1.0 / 60.0);
    rt.drag_file_handles(Some((50.0, 50.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.drop_feedback().and_then(|f| f.operation()), Some(DragOperation::Copy));
    rt.drop_file_handles(vec![FileHandle::from_bytes("b.txt", b"y".to_vec())], Some((50.0, 50.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().take_last_drop_claimed());
    assert_eq!(rt.state.handle_hits, vec!["b.txt".to_owned()]);
    assert_eq!(rt.state.desktop_hits, 0);
}

#[test]
fn web_drop_feedback_refusal_and_shift_move_work_with_handle_drops() {
    let mut rt = Runtime::new(PaneApp::default(), pane_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let shift = Mods { shift: true, ..Mods::default() };
    rt.drag_file_handles_with(Some((200.0, 120.0)), shift, DragOperations::ALL);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.drop_feedback().and_then(|f| f.operation()), Some(DragOperation::Move));

    // Moving to read-only refuses the drop and leaves claimed = false.
    rt.update(|s, _| s.read_only = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.drag_files_to_with(Some((200.0, 120.0)), shift, DragOperations::ALL));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.drop_feedback().and_then(|f| f.operation()), None);

    rt.drop_file_handles_with(
        vec![FileHandle::from_bytes("a.txt", b"1".to_vec())],
        Some((200.0, 120.0)),
        shift,
        DragOperations::ALL,
        None,
    );
    rt.frame(1.0 / 60.0);
    assert!(!rt.core_mut().take_last_drop_claimed(), "drop refused by drop_feedback must not claim");
    assert!(rt.state.pane_dropped.is_empty());

    // Leave clears hover cleanly.
    rt.update(|s, _| s.read_only = false);
    rt.frame(1.0 / 60.0);
    rt.drag_file_handles(Some((200.0, 120.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.pane_over);
    rt.drag_files_leave();
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.pane_over);
}

#[test]
fn has_drop_targets_recognizes_on_drop_file_handles() {
    #[derive(Default)]
    struct S { on: bool }
    let view = |s: &S, _cx: &mut Cx<S>| {
        let root = el().w_full().h_full();
        if s.on {
            root.child(el().key("h").size(50.0, 50.0).on_drop_file_handles(|_: &mut S, _, _| {}))
        } else {
            root
        }
    };
    let mut rt = Runtime::new(S::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().has_drop_targets());
    rt.update(|s, _| s.on = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().has_drop_targets());
}
