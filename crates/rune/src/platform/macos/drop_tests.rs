#![allow(unsafe_code)]

use super::*;
use crate::platform::macos::test_pasteboard::{self, Board};
use objc2_foundation::NSData;

/// A private pasteboard holding `items`, or None without a pasteboard.
fn board(items: &[&[(&str, &[u8])]]) -> Option<Board> {
    let pb = test_pasteboard::unique()?;
    pb.clearContents();
    let items: Vec<Retained<NSPasteboardItem>> = items.iter().map(|types| {
        let item = NSPasteboardItem::new();
        for (t, data) in *types { item.setData_forType(&NSData::with_bytes(data), &NSString::from_str(t)); }
        item
    }).collect();
    let objects: Vec<Retained<objc2::runtime::ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>>> =
        items.into_iter().map(objc2::runtime::ProtocolObject::from_retained).collect();
    assert!(pb.writeObjects(&NSArray::from_retained_slice(&objects)));
    Some(pb)
}

fn png() -> Vec<u8> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, 2, 1);
    e.set_color(png::ColorType::Rgba);
    e.write_header().unwrap().write_image_data(&[255, 0, 0, 255, 0, 255, 0, 255]).unwrap();
    out
}

fn found(pb: &NSPasteboard) -> Vec<Item> {
    items(pb).into_iter().map(|(_, i)| i).collect()
}

#[test]
fn a_file_url_is_its_path() {
    let Some(pb) = board(&[&[(FILE_URL, b"file:///tmp/notes%20one.txt")]]) else { return };
    assert_eq!(found(&pb), [Item::File("/tmp/notes one.txt".into())]);
}

#[test]
fn image_data_without_a_file_is_an_image() {
    let Some(pb) = board(&[&[("public.png", &png())], &[("public.url", b"https://e.com/a.png"), ("public.tiff", b"II*\0")]]) else { return };
    assert_eq!(found(&pb), [Item::Image("public.png", "png"), Item::Image("public.tiff", "png")]);
}

#[test]
fn a_file_url_wins_over_the_image_beside_it() {
    let Some(pb) = board(&[&[(FILE_URL, b"file:///tmp/a.png"), ("public.png", &png())]]) else { return };
    assert_eq!(found(&pb), [Item::File("/tmp/a.png".into())]);
}

#[test]
fn a_promise_is_named_for_its_type() {
    let Some(pb) = board(&[&[("com.apple.NSFilePromiseItemMetaData", b"x"), (PROMISED_TYPE, b"public.png")]]) else { return };
    assert_eq!(found(&pb), [Item::Promise(Some("png".into()))]);
}

#[test]
fn hover_paths_stand_in_for_files_to_come() {
    assert_eq!(Item::File("/tmp/a.txt".into()).hover_path(), PathBuf::from("/tmp/a.txt"));
    assert_eq!(Item::Promise(Some("png".into())).hover_path(), PathBuf::from("File.png"));
    assert_eq!(Item::Promise(None).hover_path(), PathBuf::from("File"));
    assert_eq!(Item::Image("public.tiff", "png").hover_path(), PathBuf::from("Image.png"));
}

#[test]
fn promised_types_map_to_extensions() {
    assert_eq!(extension("public.jpeg"), Some("jpg"));
    assert_eq!(extension("com.adobe.pdf"), Some("pdf"));
    assert_eq!(extension("public.data"), None);
}

#[test]
fn file_urls_resolve_to_paths() {
    assert_eq!(file_path(&NSString::from_str("file:///tmp/notes%20one.txt")), Some(PathBuf::from("/tmp/notes one.txt")));
    assert_eq!(file_path(&NSString::from_str("https://e.com/a.png")), None);
}

#[test]
fn taken_names_are_numbered() {
    let dir = drop_dir().unwrap();
    assert_eq!(free_name(&dir, "Image", "png"), dir.join("Image.png"));
    std::fs::write(dir.join("Image.png"), b"").unwrap();
    std::fs::write(dir.join("Image 2.png"), b"").unwrap();
    assert_eq!(free_name(&dir, "Image", "png"), dir.join("Image 3.png"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn text_alone_gives_nothing() {
    let Some(pb) = board(&[&[("public.utf8-plain-text", b"hello")], &[("public.url", b"https://e.com/")]]) else { return };
    assert!(found(&pb).is_empty());
}

#[test]
fn parallel_boards_do_not_collide() {
    if !test_pasteboard::available() { return; }
    const THREADS: usize = 8;
    const ROUNDS: usize = 20;
    for round in 0..ROUNDS {
        let start = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        std::thread::scope(|scope| {
            for slot in 0..THREADS {
                let start = start.clone();
                scope.spawn(move || {
                    let path = format!("/tmp/drop-test-{round}-{slot}.txt");
                    let url = format!("file://{path}");
                    start.wait();
                    let pb = board(&[&[(FILE_URL, url.as_bytes())]]).expect("pasteboard available");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    assert_eq!(found(&pb), [Item::File(PathBuf::from(path))]);
                });
            }
        });
    }
}

#[test]
fn images_are_written_named_for_their_url() {
    let Some(pb) = board(&[&[("public.png", &png())], &[("public.png", &png())], &[("public.url", b"https://e.com/img/kitten.jpg?w=2"), ("public.png", &png())]]) else { return };
    let dir = drop_dir().unwrap();
    let entries = items(&pb);
    let paths: Vec<PathBuf> = entries.iter().filter_map(|(item, f)| match f {
        Item::Image(k, e) => {
            // SAFETY: `item` is a live `NSPasteboardItem` returned from `items(&pb)`.
            let staged = unsafe { stage_image(item, k, e) }?;
            write_staged_image_with(&staged, || Some(dir.as_path()))
        }
        _ => None,
    }).collect();
    let names: Vec<_> = paths.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(names, ["Image.png", "Image 2.png", "kitten.png"]);
    assert_eq!(std::fs::read(&paths[0]).unwrap(), png());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn staged_image_drop_offloads_dir_transcode_and_write_off_calling_thread() {
    use objc2_app_kit::NSBitmapImageRep;
    use std::sync::mpsc;

    // Encode a valid 2x1 TIFF to verify off-thread TIFF -> PNG transcoding as well as raw PNG.
    let png_bytes = png();
    let tiff_bytes = autoreleasepool(|_| {
        let rep = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(&png_bytes))
            .expect("NSBitmapImageRep from test PNG");
        let tiff = rep.TIFFRepresentation().expect("TIFFRepresentation");
        // SAFETY: `tiff` is retained for this closure and not mutated while borrowed.
        unsafe { tiff.as_bytes_unchecked() }.to_vec()
    });
    let Some(pb) = board(&[
        &[(FILE_URL, b"file:///tmp/first.txt")],
        &[("public.url", b"https://e.com/img/photo.tiff"), ("public.tiff", &tiff_bytes)],
        &[("public.png", &png_bytes)],
        &[(FILE_URL, b"file:///tmp/last.txt")],
    ]) else { return };

    let raw_items = items(&pb);
    let staged: Vec<StagedEntry> = raw_items.iter().filter_map(|(item, found)| match found {
        Item::File(path) => Some(StagedEntry::File(path.clone())),
        Item::Image(k, e) => {
            // SAFETY: `item` is a live `NSPasteboardItem` returned from `items(&pb)`.
            unsafe { stage_image(item, k, e) }.map(StagedEntry::Image)
        }
        Item::Promise(_) => None,
    }).collect();
    assert_eq!(staged.len(), 4);

    let caller_thread = std::thread::current().id();
    let (tx, rx) = mpsc::channel();
    assert!(spawn_image_drop_with(staged, (12.0, 34.0), move |step| {
        tx.send((std::thread::current().id(), step)).ok();
    }));

    let (worker_thread, step) = rx.recv().expect("background drop delivers");
    assert_ne!(worker_thread, caller_thread, "image dir/transcode/write must run off the caller thread");
    let FileStep::Drop(paths, at) = step else { panic!("expected FileStep::Drop, got {step:?}") };
    assert_eq!(at, Some((12.0, 34.0)));
    assert_eq!(paths.len(), 4);
    assert_eq!(paths[0], PathBuf::from("/tmp/first.txt"));
    assert_eq!(paths[1].file_name().unwrap(), "photo.png");
    assert!(std::fs::read(&paths[1]).unwrap().starts_with(b"\x89PNG"));
    assert_eq!(paths[2].file_name().unwrap(), "Image.png");
    assert_eq!(std::fs::read(&paths[2]).unwrap(), png_bytes);
    assert_eq!(paths[3], PathBuf::from("/tmp/last.txt"));

    // Both written images share one drop directory; clean it up.
    assert_eq!(paths[1].parent(), paths[2].parent());
    if let Some(dir) = paths[1].parent() {
        std::fs::remove_dir_all(dir).ok();
    }
}

#[test]
fn corrupt_tiff_only_drop_leaves_without_creating_temp_dir_and_preserves_sibling_files() {
    use std::sync::mpsc;

    let bad_tiff = StagedImage {
        kind: "public.tiff",
        ext: "png",
        stem: "broken".into(),
        bytes: b"not a valid tiff".to_vec(),
    };
    let mut created_dir = false;
    assert_eq!(
        write_staged_image_with(&bad_tiff, || -> Option<&Path> {
            created_dir = true;
            None
        }),
        None,
    );
    assert!(!created_dir, "corrupt TIFF must fail before creating a temp directory");

    // Corrupt TIFF alone delivers FileStep::Leave.
    let (tx, rx) = mpsc::channel();
    assert!(spawn_image_drop_with(vec![StagedEntry::Image(bad_tiff)], (5.0, 6.0), move |step| {
        tx.send(step).ok();
    }));
    assert_eq!(rx.recv().unwrap(), FileStep::Leave);

    // Corrupt TIFF beside a plain file still delivers the plain file.
    let entries = vec![
        StagedEntry::File(PathBuf::from("/tmp/keep.txt")),
        StagedEntry::Image(StagedImage {
            kind: "public.tiff",
            ext: "png",
            stem: "broken".into(),
            bytes: b"not a tiff".to_vec(),
        }),
    ];
    assert_eq!(materialize_entries(entries), vec![PathBuf::from("/tmp/keep.txt")]);
}

#[test]
fn pending_drop_merges_leading_images_and_promises_in_either_completion_order() {
    // Order 1: images finish first, then two promises.
    let mut p = PendingDrop::new(3, Vec::new());
    assert_eq!(p.finish_leading(vec!["file.txt".into(), "img.png".into()]), None);
    assert_eq!(p.finish_promise(Some("p1.pdf".into())), None);
    assert_eq!(
        p.finish_promise(Some("p2.pdf".into())),
        Some(vec!["file.txt".into(), "img.png".into(), "p1.pdf".into(), "p2.pdf".into()]),
    );

    // Order 2: promise finishes before images finish; item order stays leading-then-promised.
    let mut p2 = PendingDrop::new(2, Vec::new());
    assert_eq!(p2.finish_promise(Some("p1.pdf".into())), None);
    assert_eq!(
        p2.finish_leading(vec!["img.png".into()]),
        Some(vec!["img.png".into(), "p1.pdf".into()]),
    );

    // Failed promise + empty leading yields empty Vec (turns into FileStep::Leave).
    let mut p3 = PendingDrop::new(2, Vec::new());
    assert_eq!(p3.finish_promise(None), None);
    assert_eq!(p3.finish_leading(Vec::new()), Some(Vec::new()));
}

#[test]
fn pending_drop_delivers_once_and_ignores_callbacks_after_it() {
    // A promise that calls back more often than counted, then fails: no second drop.
    let mut p = PendingDrop::new(1, vec!["file.txt".into()]);
    assert_eq!(p.finish_promise(Some("p1.pdf".into())), Some(vec!["file.txt".into(), "p1.pdf".into()]));
    assert_eq!(p.finish_promise(Some("p2.pdf".into())), None);
    assert_eq!(p.finish_promise(None), None);
    assert_eq!(p.finish_leading(vec!["late.png".into()]), None);
    assert_eq!(p.finish_registering(), None);

    // An empty drop (its one promise failed) becomes one Leave, never a second `Some(vec![])`.
    let mut p = PendingDrop::new(1, Vec::new());
    assert_eq!(p.finish_promise(None), Some(Vec::new()));
    assert_eq!(p.finish_promise(None), None);
    assert_eq!(p.finish_promise(Some("late.pdf".into())), None);
}

#[test]
fn pending_drop_waits_for_every_receiver_to_be_asked() {
    // A fast source answers while `receive` is still asking: nothing lands before registration ends.
    let mut p = PendingDrop::registering(vec!["file.txt".into()]);
    assert_eq!(p.finish_promise(Some("a.png".into())), None, "answered before it was counted");
    p.add_expected(1);
    p.add_expected(2);
    assert_eq!(p.finish_promise(Some("b1.png".into())), None);
    assert_eq!(p.finish_promise(Some("b2.png".into())), None, "everything is in, but receivers are still being asked");
    assert_eq!(
        p.finish_registering(),
        Some(vec!["file.txt".into(), "a.png".into(), "b1.png".into(), "b2.png".into()]),
    );
    assert_eq!(p.finish_promise(Some("extra.png".into())), None);
    assert_eq!(p.finish_registering(), None);

    // An old-style promise naming more files than types: the drop waits for each file.
    let mut p = PendingDrop::registering(Vec::new());
    p.add_expected(1); // staged images
    p.add_expected(3); // fileNames.count() == 3 > fileTypes.count() == 1
    assert_eq!(p.finish_registering(), None);
    assert_eq!(p.finish_promise(Some("1.pdf".into())), None);
    assert_eq!(p.finish_leading(vec!["img.png".into()]), None);
    assert_eq!(p.finish_promise(Some("2.pdf".into())), None, "not before its third file");
    assert_eq!(
        p.finish_promise(None),
        Some(vec!["img.png".into(), "1.pdf".into(), "2.pdf".into()]),
    );
    // Counting after delivery changes nothing.
    p.add_expected(5);
    assert_eq!(p.finish_registering(), None);
}

#[test]
fn drop_callbacks_answer_refused_when_their_body_panics() {
    assert_eq!(contained(7usize, || 1), 1);
    assert_eq!(contained(0usize, || panic!("boom")), 0);
    assert!(!contained(Bool::NO, || -> Bool { panic!("boom") }).as_bool());
}

#[test]
fn url_stems() {
    assert_eq!(url_stem("https://e.com/a/cat.photo.png?x=1").as_deref(), Some("cat.photo"));
    assert_eq!(url_stem("https://e.com/"), None);
    assert_eq!(url_stem("https://e.com"), None);
    assert_eq!(url_stem("data:image/png;base64,AAAA"), None);
}

#[test]
fn the_operation_follows_the_source() {
    assert_eq!(operation(1 | 2 | 16), 1);
    assert_eq!(operation(4), 4);
    assert_eq!(operation(0), 0);
    assert_eq!(operation(2), 0);
}

#[test]
fn moves_coalesce_and_steps_track_the_drag() {
    let key = 0xd0d0;
    let _guard = register(key);
    push(key, FileStep::Enter(vec!["a".into()], Some((1.0, 1.0))));
    push(key, FileStep::Move((2.0, 2.0)));
    push(key, FileStep::Move((3.0, 3.0)));
    assert!(over(key));
    push(key, FileStep::Drop(vec!["a".into()], Some((3.0, 3.0))));
    assert!(!over(key));
    let steps = take_key(key);
    assert_eq!(steps, [
        FileStep::Enter(vec!["a".into()], Some((1.0, 1.0))),
        FileStep::Move((3.0, 3.0)),
        FileStep::Drop(vec!["a".into()], Some((3.0, 3.0))),
    ]);
}

#[test]
fn dropping_guard_prunes_view_and_rejects_stale_promises_on_recycled_address() {
    let key = 0xd0d1;
    let first = register(key);
    let stale_token = first.token;
    push(key, FileStep::Enter(vec!["stale".into()], Some((1.0, 1.0))));
    assert!(over(key));

    drop(first);
    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)), "dropping the guard must prune DESTS");
    assert!(!over(key));

    // A late promise arriving after the window closed must not re-insert into DESTS.
    push_for(key, stale_token, FileStep::Drop(vec!["late".into()], Some((2.0, 2.0))));
    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)));

    // A new window allocated at the same content view address starts clean and ignores the
    // closed window's late promise.
    let second = register(key);
    assert_ne!(second.token, stale_token);
    assert!(!over(key));
    assert!(take_key(key).is_empty());

    push_for(key, stale_token, FileStep::Drop(vec!["late".into()], Some((2.0, 2.0))));
    assert!(take_key(key).is_empty());

    push_for(key, second.token, FileStep::Drop(vec!["fresh".into()], Some((4.0, 5.0))));
    assert_eq!(take_key(key), [FileStep::Drop(vec!["fresh".into()], Some((4.0, 5.0)))]);

    drop(second);
    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)));
}

#[test]
fn kvo_observed_drop_subclass_in_both_orders() {
    use objc2_foundation::NSObject;
    let key = NSString::from_str("probe");
    let observer = NSObject::new();

    // Order 1: Rune subclasses first, then KVO observes and removes the observer.
    let below = NSObject::new();
    // SAFETY: `below` and `observer` are live `NSObject` instances; KVO selectors match Foundation.
    unsafe {
        assert!(subclass_view(&below));
        assert!(has_subclass(&below, b"RuneDrops_"));
        let _: () = msg_send![&*below, addObserver: &*observer, forKeyPath: &*key, options: 0usize, context: std::ptr::null_mut::<std::ffi::c_void>()];
        let kvo_class = below.class();
        assert!(kvo_class.name().to_bytes().starts_with(b"NSKVONotifying_"));
        assert!(subclass_view(&below), "already-subclassed view stays valid beneath KVO");
        assert!(std::ptr::eq(below.class(), kvo_class), "KVO's class must stay on top");
        let _: () = msg_send![&*below, removeObserver: &*observer, forKeyPath: &*key];
    }

    // Order 2: KVO observes first, then Rune runs, then KVO removes the observer.
    let above = NSObject::new();
    // SAFETY: `above` and `observer` are live `NSObject` instances; KVO selectors match Foundation.
    unsafe {
        let _: () = msg_send![&*above, addObserver: &*observer, forKeyPath: &*key, options: 0usize, context: std::ptr::null_mut::<std::ffi::c_void>()];
        let kvo_class = above.class();
        assert!(kvo_class.name().to_bytes().starts_with(b"NSKVONotifying_"));
        assert!(!subclass_view(&above), "skip already KVO-observed view");
        assert!(std::ptr::eq(above.class(), kvo_class), "KVO's class must stay on top");
        let _: () = msg_send![&*above, removeObserver: &*observer, forKeyPath: &*key];
    }
}

#[test]
fn plain_text_pasteboard_extracts_utf8_and_plain_text_and_tracks_over_text() {
    let Some(pb) = board(&[&[(UTF8_TEXT, b"hello mac")], &[(PLAIN_TEXT, b"second line")]]) else { return };
    assert!(has_text_item(&pb));
    assert_eq!(text_from_pasteboard(&pb).as_deref(), Some("hello mac\nsecond line"));

    let key = 0xfeed_cafeusize;
    let guard = register(key);
    push(key, FileStep::EnterTextWith {
        at: (10.0, 20.0),
        mods: crate::Mods::default(),
        allowed: crate::DragOperations::COPY,
        operation: None,
    });
    assert_eq!(drag_state(key), (true, true, None));
    push(key, FileStep::DropTextWith {
        text: "hello mac".into(),
        at: (10.0, 20.0),
        mods: crate::Mods::default(),
        allowed: crate::DragOperations::COPY,
        operation: Some(crate::DragOperation::Copy),
    });
    assert_eq!(drag_state(key), (false, false, None));
    drop(guard);
}

#[test]
fn promise_wins_over_transient_file_url_and_image_on_same_item() {
    let Some(pb) = board(&[
        &[
            (FILE_URL, b"file:///var/folders/ab/cd/T/TemporaryItems/NSIRD_screencaptureui_1/.Screenshot.png"),
            ("com.apple.NSFilePromiseItemMetaData", b"x"),
            (PROMISED_TYPE, b"public.png"),
            ("public.png", &png()),
        ],
        &[
            (FILE_URL, b"file:///var/folders/ab/cd/T/TemporaryItems/NSIRD_screencaptureui_2/.Capture.webp"),
            ("com.apple.NSFilePromiseItemMetaData", b"x"),
            (PROMISED_TYPE, b"public.data"),
            (PROMISED_NAME, b"Capture.webp"),
        ],
        &[
            (FILE_URL, b"file:///var/folders/ab/cd/T/TemporaryItems/NSIRD_screencaptureui_3/.Shot.heic"),
            ("com.apple.NSFilePromiseItemMetaData", b"x"),
        ],
    ]) else { return };
    assert_eq!(
        found(&pb),
        [
            Item::Promise(Some("png".into())),
            Item::Promise(Some("webp".into())),
            Item::Promise(Some("heic".into())),
        ],
    );
}

#[test]
fn empty_or_invalid_file_url_falls_through_to_promise_or_image() {
    let Some(pb) = board(&[
        &[(FILE_URL, b""), ("public.png", &png())],
        &[(FILE_URL, b"https://example.com/not-a-file.png"), ("public.tiff", b"II*\0")],
        &[(FILE_URL, b""), ("com.apple.NSFilePromiseItemMetaData", b"x"), (PROMISED_TYPE, b"com.adobe.pdf")],
    ]) else { return };
    assert_eq!(
        found(&pb),
        [
            Item::Image("public.png", "png"),
            Item::Image("public.tiff", "png"),
            Item::Promise(Some("pdf".into())),
        ],
    );
}

#[test]
fn ephemeral_drop_path_detection() {
    assert!(is_ephemeral_drop_path(Path::new("/var/folders/ab/cd/T/TemporaryItems/NSIRD_screencaptureui_1/.Screenshot.png")));
    assert!(is_ephemeral_drop_path(Path::new("/private/var/folders/ab/cd/T/com.apple.screencaptureui/Shot.png")));
    assert!(is_ephemeral_drop_path(Path::new("/Users/alice/Desktop/.TemporaryItems/folders.501/TemporaryItems/a.png")));
    assert!(is_ephemeral_drop_path(Path::new("/Users/alice/Docs/(A Document Being Saved By Preview)/report.pdf")));
    assert!(is_ephemeral_drop_path(Path::new("/Users/alice/Library/Containers/com.apple.mail/Data/tmp/photo.jpg")));
    assert!(is_ephemeral_drop_path(Path::new("/Users/alice/Library/Containers/com.apple.mail/Data/Library/Mail Downloads/1/doc.pdf")));

    assert!(!is_ephemeral_drop_path(Path::new("/var/folders/ab/cd/T/rune-drops/123-456-0/Image.png")));
    assert!(!is_ephemeral_drop_path(Path::new("/Users/alice/Desktop/photo.png")));
    assert!(!is_ephemeral_drop_path(Path::new("/Users/alice/Desktop/NSIRD_notes.txt")));
    assert!(!is_ephemeral_drop_path(Path::new("/Users/alice/Desktop/TemporaryItems.txt")));
    assert!(!is_ephemeral_drop_path(Path::new("/Volumes/Work/clip.mov")));
    assert!(!is_ephemeral_drop_path(Path::new("/Applications/Safari.app")));
    assert!(!is_ephemeral_drop_path(Path::new("/tmp/notes.txt")));
}

#[test]
fn ephemeral_file_snapshot_survives_immediate_source_deletion_and_strips_leading_dot() {
    let scratch = std::env::temp_dir()
        .join("TemporaryItems")
        .join(format!("NSIRD_rune_test_{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let ephemeral = scratch.join(".Screenshot 2026-12-14.png");
    let png_bytes = png();
    std::fs::write(&ephemeral, &png_bytes).unwrap();
    assert!(is_ephemeral_drop_path(&ephemeral));

    let url = NSURL::fileURLWithPath(&NSString::from_str(&ephemeral.to_string_lossy()))
        .absoluteString()
        .expect("file URL string")
        .to_string();
    let Some(pb) = board(&[&[(FILE_URL, url.as_bytes())]]) else {
        std::fs::remove_dir_all(&scratch).ok();
        return;
    };

    let raw = items(&pb);
    assert_eq!(raw.len(), 1);
    let (item, Item::File(path)) = &raw[0] else { panic!("expected Item::File") };
    // SAFETY: `item` is a live `NSPasteboardItem` returned from `items(&pb)`.
    let entry = unsafe { stage_file_item(item, path) }.expect("ephemeral file pinned");
    assert!(entry.needs_background_write(), "ephemeral snapshot must materialize on worker thread");

    // Simulate `screencaptureui` unlinking the temporary file immediately when the drag ends.
    std::fs::remove_file(&ephemeral).unwrap();
    assert!(!ephemeral.exists());

    let paths = materialize_entries(vec![entry]);
    assert_eq!(paths.len(), 1);
    let materialized = &paths[0];
    assert_eq!(materialized.file_name().unwrap(), "Screenshot 2026-12-14.png");
    assert_eq!(std::fs::read(materialized).unwrap(), png_bytes);

    if let Some(dir) = materialized.parent() {
        std::fs::remove_dir_all(dir).ok();
    }
    std::fs::remove_dir_all(&scratch).ok();
}

#[test]
fn already_deleted_ephemeral_file_falls_back_to_pasteboard_image_bytes() {
    let missing = PathBuf::from(format!(
        "/var/folders/ab/cd/T/TemporaryItems/NSIRD_rune_missing_{}/.Gone.png",
        std::process::id(),
    ));
    let url = format!("file://{}", missing.to_string_lossy());
    let png_bytes = png();

    let Some(pb) = board(&[
        &[(FILE_URL, url.as_bytes()), ("public.png", &png_bytes)],
        &[(FILE_URL, url.as_bytes())],
    ]) else { return };

    let raw = items(&pb);
    assert_eq!(raw.len(), 2);

    // Item 0: vanished ephemeral file with pasteboard PNG -> falls back to staged image bytes.
    let (item0, Item::File(path0)) = &raw[0] else { panic!("expected Item::File for item 0") };
    // SAFETY: `item0` is a live `NSPasteboardItem` returned from `items(&pb)`.
    let entry0 = unsafe { stage_file_item(item0, path0) }.expect("falls back to pasteboard PNG");
    assert!(matches!(entry0, StagedEntry::Image(_)));
    let paths = materialize_entries(vec![entry0]);
    assert_eq!(paths.len(), 1);
    assert_eq!(std::fs::read(&paths[0]).unwrap(), png_bytes);
    if let Some(dir) = paths[0].parent() {
        std::fs::remove_dir_all(dir).ok();
    }

    // Item 1: vanished ephemeral file with no image fallback -> omitted instead of emitting dead path.
    let (item1, Item::File(path1)) = &raw[1] else { panic!("expected Item::File for item 1") };
    // SAFETY: `item1` is a live `NSPasteboardItem` returned from `items(&pb)`.
    assert!(unsafe { stage_file_item(item1, path1) }.is_none());
}
