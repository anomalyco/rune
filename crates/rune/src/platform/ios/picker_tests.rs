use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::file_dialog::{FileDialogKind, FileDialogOptions};
use crate::{Cx, El, Env, Runtime, Tx, el};

use super::picker::*;

#[test]
fn content_types_for_folder_always_uses_public_folder() {
    let opts = FileDialogOptions::default().filter("Images", &["png", "jpg"]);
    assert_eq!(
        content_types_for(FileDialogKind::Folder, &opts.filters),
        vec![ContentTypeSpec::Identifier("public.folder".into())],
    );
}

#[test]
fn content_types_for_save_is_empty_for_export_mode() {
    let opts = FileDialogOptions::default().filter("JSON", &["json"]);
    assert!(content_types_for(FileDialogKind::Save, &opts.filters).is_empty());
}

#[test]
fn content_types_for_open_falls_back_to_public_item_when_unfiltered_or_wildcard() {
    assert_eq!(
        content_types_for(FileDialogKind::Open, &[]),
        vec![ContentTypeSpec::Identifier("public.item".into())],
    );
    let wildcard = FileDialogOptions::default()
        .filter("Images", &["png"])
        .filter("All", &["*"]);
    assert_eq!(
        content_types_for(FileDialogKind::Open, &wildcard.filters),
        vec![ContentTypeSpec::Identifier("public.item".into())],
    );
    let all_mime = FileDialogOptions::default().filter("Any", &["*/*"]);
    assert_eq!(
        content_types_for(FileDialogKind::Open, &all_mime.filters),
        vec![ContentTypeSpec::Identifier("public.item".into())],
    );
}

#[test]
fn content_types_for_open_maps_and_deduplicates_extensions_and_mimes() {
    let opts = FileDialogOptions::default()
        .filter("Images", &["*.PNG", ".jpg", "jpeg", "image/jpeg", "image/png"])
        .filter("Custom", &[".rs", "RS", "application/vnd.rune+json"]);
    assert_eq!(
        content_types_for(FileDialogKind::Open, &opts.filters),
        vec![
            ContentTypeSpec::Identifier("public.png".into()),
            ContentTypeSpec::Identifier("public.jpeg".into()),
            ContentTypeSpec::Extension("rs".into()),
            ContentTypeSpec::MimeType("application/vnd.rune+json".into()),
        ],
    );
}

#[test]
fn content_types_for_open_maps_mime_media_ranges_to_apple_utis() {
    let opts = FileDialogOptions::default().filter(
        "Media",
        &["image/*", "audio/*", "video/*", "text/*", "font/*", "application/*"],
    );
    assert_eq!(
        content_types_for(FileDialogKind::Open, &opts.filters),
        vec![
            ContentTypeSpec::Identifier("public.image".into()),
            ContentTypeSpec::Identifier("public.audio".into()),
            ContentTypeSpec::Identifier("public.movie".into()),
            ContentTypeSpec::Identifier("public.text".into()),
            ContentTypeSpec::Identifier("public.font".into()),
            ContentTypeSpec::Identifier("public.data".into()),
        ],
    );
    // Unknown media range widens safely to public.item.
    let unknown = FileDialogOptions::default().filter("X", &["x-custom/*"]);
    assert_eq!(
        content_types_for(FileDialogKind::Open, &unknown.filters),
        vec![ContentTypeSpec::Identifier("public.item".into())],
    );
}

#[test]
fn content_types_for_open_ignores_invalid_entries_and_falls_back_safely() {
    let bad = FileDialogOptions::default().filter("Bad", &["", "   ", "bad\0ext", "a/b/c"]);
    assert_eq!(
        content_types_for(FileDialogKind::Open, &bad.filters),
        vec![ContentTypeSpec::Identifier("public.item".into())],
    );
}

#[test]
fn suggested_save_file_name_sanitizes_and_infers_extension() {
    assert_eq!(
        suggested_save_file_name(&FileDialogOptions {
            file_name: Some("report.pdf".into()),
            ..Default::default()
        }),
        "report.pdf",
    );
    assert_eq!(
        suggested_save_file_name(&FileDialogOptions {
            file_name: Some("../../secret/notes.md".into()),
            ..Default::default()
        }),
        "notes.md",
    );
    assert_eq!(
        suggested_save_file_name(&FileDialogOptions {
            file_name: Some("...".into()),
            ..Default::default()
        }
        .filter("JSON", &["json"])),
        "Untitled.json",
    );
    assert_eq!(
        suggested_save_file_name(&FileDialogOptions {
            file_name: Some("bad\0name:here".into()),
            ..Default::default()
        }),
        "badnamehere",
    );
    assert_eq!(suggested_save_file_name(&FileDialogOptions::default()), "Untitled");
}

#[test]
fn take_pick_claims_dialog_once_and_delivers_single_and_multi_answers() {
    #[derive(Default)]
    struct S {
        single: Vec<Result<Option<PathBuf>, String>>,
        many: Vec<Result<Option<Vec<PathBuf>>, String>>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el()
    }
    let mut rt = Runtime::new(S::default(), view, (390.0, 844.0), Env::new(true, 3.0));
    rt.frame(0.0);

    // Request a single-file open dialog.
    rt.update(|_: &mut S, tx: &mut Tx| {
        let opts = FileDialogOptions {
            title: "Open".into(),
            directory: Some(PathBuf::from("/Documents")),
            ..Default::default()
        }
        .filter("Markdown", &["md"]);
        tx.open_file(opts, |s: &mut S, res, _| {
            s.single.push(res.map_err(|e| e.0));
        });
    });

    let req = take_pick(rt.core_mut()).expect("pending dialog claimed");
    assert_eq!(req.kind, FileDialogKind::Open);
    assert!(!req.multiple);
    assert!(!req.handles);
    assert_eq!(
        req.content_types,
        vec![ContentTypeSpec::Identifier("net.daringfireball.markdown".into())],
    );
    assert_eq!(req.directory, Some(PathBuf::from("/Documents")));
    assert!(take_pick(rt.core_mut()).is_none(), "showing dialog is not claimed twice");

    // Stale answer id is ignored; real id delivers path.
    rt.core_mut().answer_file_dialog(req.id + 99, paths_outcome(false, Some(vec![PathBuf::from("/wrong.md")])));
    rt.core_mut().answer_file_dialog(req.id, paths_outcome(false, Some(vec![PathBuf::from("/Documents/readme.md")])));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.single, vec![Ok(Some(PathBuf::from("/Documents/readme.md")))]);

    // Request a multi-file open dialog and cancel it.
    rt.update(|_: &mut S, tx: &mut Tx| {
        tx.open_files(FileDialogOptions::default(), |s: &mut S, res, _| {
            s.many.push(res.map_err(|e| e.0));
        });
    });
    let req2 = take_pick(rt.core_mut()).expect("multi dialog claimed");
    assert!(req2.multiple);
    rt.core_mut().answer_file_dialog(req2.id, paths_outcome(true, None));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.many, vec![Ok(None)]);

    // Request a save dialog and answer with an error outcome.
    rt.update(|_: &mut S, tx: &mut Tx| {
        tx.save_file(FileDialogOptions::default(), |s: &mut S, res, _| {
            s.single.push(res.map_err(|e| e.0));
        });
    });
    let req3 = take_pick(rt.core_mut()).expect("save dialog claimed");
    assert_eq!(req3.kind, FileDialogKind::Save);
    assert_eq!(req3.suggested_name, "Untitled");
    rt.core_mut().answer_file_dialog(req3.id, error_outcome("no view controller"));
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.single[1], Err("no view controller".to_owned()));
}

#[test]
fn security_scope_tracker_deduplicates_evicts_fifo_and_releases_on_clear() {
    struct CountingGuard(Arc<AtomicUsize>);
    impl Drop for CountingGuard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    let mut tracker = SecurityScopeTracker::with_capacity(2);

    tracker.track(PathBuf::from("/a"), CountingGuard(Arc::clone(&drops)));
    tracker.track(PathBuf::from("/b"), CountingGuard(Arc::clone(&drops)));
    assert_eq!(tracker.len(), 2);
    assert_eq!(drops.load(Ordering::SeqCst), 0);

    // Re-picking "/a" refreshes its recency and drops the redundant new guard (1:1 start/stop).
    tracker.track(PathBuf::from("/a"), CountingGuard(Arc::clone(&drops)));
    assert_eq!(tracker.len(), 2);
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    // Adding "/c" evicts "/b" (now the oldest) and keeps "/a" and "/c".
    tracker.track(PathBuf::from("/c"), CountingGuard(Arc::clone(&drops)));
    assert_eq!(tracker.len(), 2);
    assert_eq!(drops.load(Ordering::SeqCst), 2);
    assert!(tracker.contains(&PathBuf::from("/a")));
    assert!(!tracker.contains(&PathBuf::from("/b")));
    assert!(tracker.contains(&PathBuf::from("/c")));

    // Shutdown clears and releases all remaining active guards.
    tracker.clear();
    assert_eq!(tracker.len(), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 4);
}